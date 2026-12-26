//! Shorter output of the commands agents run on this computer (`run_on_host`, `exec`), with
//! the rtk (<https://github.com/rtk-ai/rtk>) the user installed here. Agents read a tool's
//! answer again with every later turn, so 200 passed tests are better one line.
//!
//! The command itself runs as always: the user approves the real one, and its exit code
//! counts. Only its finished output goes through `rtk pipe`. The whole output is kept in the
//! sandbox, where the agent can search it. Commands in the sandbox itself are shortened there
//! by rtk's own hooks (`sandbox.rs`).
//!
//! A filter must never hide a failure, so PromptScope picks it by a line only that tool
//! prints (`rtk pipe`'s own guess takes a compiler error for a search result), needs a
//! version whose filters it was tried with, and drops a short version of a failed run that
//! does not say what failed.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::compose::Ran;

/// Where the user gets rtk.
pub const RTK_URL: &str = "https://github.com/rtk-ai/rtk#installation";
/// The first version used. 0.40 calls a pytest run that could not start "No tests collected",
/// and has no filter for PHPUnit.
const MIN_VERSION: (u32, u32) = (1, 4);
/// Shorter output than this stays as it is.
const WORTH: usize = 2_000;
/// rtk takes milliseconds; after this the output is shown without it.
const RTK_TIMEOUT: Duration = Duration::from_secs(5);

/// The rtk on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PcRtk {
    Missing,
    /// Its version, older than `MIN_VERSION`.
    Old(String),
    Ready {
        path: PathBuf,
        version: String,
    },
}

/// Look for rtk on this computer's PATH.
pub fn find_rtk() -> PcRtk {
    let Some(path) = crate::host::find("rtk") else {
        return PcRtk::Missing;
    };
    let said = run(&path, &["--version"], "").unwrap_or_default();
    match version(&said) {
        None => PcRtk::Missing, // another program called rtk
        Some((v, version)) if v < MIN_VERSION => PcRtk::Old(version),
        Some((_, version)) => PcRtk::Ready { path, version },
    }
}

/// `rtk 1.4.0` as numbers to compare and as text.
fn version(said: &str) -> Option<((u32, u32), String)> {
    let text = said
        .trim()
        .strip_prefix("rtk ")?
        .split_whitespace()
        .next()?;
    let mut parts = text.split('.').map(|p| p.parse().ok());
    Some(((parts.next()??, parts.next()??), text.to_string()))
}

/// What the agent gets of a finished run: a short version when the user wants that and rtk
/// can make one, else its end. Whatever is left out, it is told where the whole output is.
pub fn answer(ran: &Ran) -> String {
    if ran.text.len() < WORTH || !crate::settings::Settings::load().shorten_output {
        return ran.capped();
    }
    let short = match find_rtk() {
        PcRtk::Ready { path, .. } => shorten(&path, ran),
        _ => None,
    };
    shown(ran, short, |text| crate::sandbox::keep_output(text).ok())
}

fn shown(ran: &Ran, short: Option<String>, keep: impl Fn(&str) -> Option<String>) -> String {
    let capped = ran.capped();
    if short.is_none() && !ran.is_cut() {
        return capped;
    }
    // Without the whole output to look at, leave out no more than ever.
    let Some(path) = keep(&ran.text) else {
        return capped;
    };
    let lines = ran.text.lines().count();
    match short {
        Some(s) => format!(
            "{}\n\n(Shortened by rtk. The full output, {lines} lines, is in this sandbox: {path})",
            s.trim_end()
        ),
        None => format!("{capped}\n\n(The full output, {lines} lines, is in this sandbox: {path})"),
    }
}

/// The short version of a run's output, if there is a good one.
fn shorten(rtk: &Path, ran: &Ran) -> Option<String> {
    if ran.stopped.is_some() {
        return None; // stopped halfway: its last lines matter, not a summary
    }
    let short = run(rtk, &["pipe", "-f", filter(&ran.text)?], &ran.text)?;
    keeps_the_result(&short, ran).then_some(short)
}

/// Whether the short version is shorter, and still says so when the run failed.
fn keeps_the_result(short: &str, ran: &Ran) -> bool {
    let lower = short.to_lowercase();
    !short.trim().is_empty()
        && short.len() < ran.text.len()
        && (ran.ok || lower.contains("fail") || lower.contains("error"))
}

/// rtk's filter for the tool that printed this, known by a line only it prints. `None` for
/// other tools, and when several ran: a filter shows only its own.
fn filter(text: &str) -> Option<&'static str> {
    let of_line = |l: &str| {
        if l.starts_with("PHPUnit ") && l.contains("by Sebastian Bergmann") {
            Some("phpunit")
        } else if l.starts_with('=') && l.contains(" test session starts ") {
            Some("pytest")
        } else if l.starts_with("test result: ") {
            Some("cargo-test")
        } else if l.contains("): error TS") {
            Some("tsc")
        } else {
            None
        }
    };
    let mut found = text.lines().filter_map(of_line);
    let first = found.next()?;
    found.all(|f| f == first).then_some(first)
}

/// Run rtk with `input`; its output if it succeeds in time.
fn run(rtk: &Path, args: &[&str], input: &str) -> Option<String> {
    let mut cmd = std::process::Command::new(rtk);
    cmd.args(args)
        .env("RTK_TELEMETRY_DISABLED", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // no console window
    }
    let mut child = cmd.spawn().ok()?;
    let (mut stdin, mut stdout) = (child.stdin.take()?, child.stdout.take()?);
    let input = input.as_bytes().to_vec();
    std::thread::spawn(move || {
        let _ = stdin.write_all(&input);
    });
    let reader = std::thread::spawn(move || {
        let mut out = vec![];
        stdout.read_to_end(&mut out).map(|_| out)
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < RTK_TIMEOUT => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let out = reader.join().ok()?.ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&out).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ran(ok: bool, text: &str) -> Ran {
        Ran {
            ok,
            text: text.into(),
            stopped: None,
        }
    }

    const PHPUNIT: &str = "PHPUnit 9.6.34 by Sebastian Bergmann and contributors.\n\n...F\n\nThere was 1 failure:\n\n1) CartTest::testTotal\nFailed asserting that 2 is identical to 3.\n\nFAILURES!\nTests: 4, Assertions: 4, Failures: 1.\n";

    #[test]
    fn versions_are_read() {
        assert_eq!(version("rtk 1.4.0\n").unwrap().0, (1, 4));
        assert_eq!(version("rtk 0.40.0").unwrap().1, "0.40.0");
        assert!(version("Rust Type Kit 0.1").is_none());
        assert!(version("").is_none());
        assert!((0, 40) < MIN_VERSION && MIN_VERSION < (1, 10));
    }

    #[test]
    fn the_filter_fits_the_tool_that_ran() {
        assert_eq!(filter(PHPUNIT), Some("phpunit"));
        assert_eq!(
            filter("yarn run v1\n=========== test session starts ====\n"),
            Some("pytest")
        );
        assert_eq!(
            filter("   Compiling a\ntest result: ok. 1 passed\ntest result: ok. 2 passed\n"),
            Some("cargo-test")
        );
        assert_eq!(filter("$ tsc\na.ts(1,7): error TS2322: no\n"), Some("tsc"));
        // A compiler error is no search result, and nothing else has a filter.
        assert_eq!(filter("error: unclosed\n --> src/lib.rs:151:22\n"), None);
        assert_eq!(filter("M  a.rs\n"), None);
        // Two tools: a filter would hide one of them.
        assert_eq!(
            filter(&format!("a.ts(1,7): error TS2322: no\n{PHPUNIT}")),
            None
        );
    }

    #[test]
    fn a_short_version_must_not_hide_a_failure() {
        let failed = ran(false, &PHPUNIT.repeat(3));
        assert!(!keeps_the_result("Pytest: No tests collected", &failed));
        assert!(keeps_the_result("Pytest: 1 failed", &failed));
        assert!(!keeps_the_result(" ", &ran(true, PHPUNIT)));
        assert!(keeps_the_result("4 passed", &ran(true, PHPUNIT)));
        assert!(!keeps_the_result(&"x".repeat(9999), &ran(true, PHPUNIT)));
    }

    #[test]
    fn the_agent_is_told_where_the_rest_is() {
        let keep = |_: &str| Some("/tmp/x.txt".to_string());
        let r = ran(true, &"line\n".repeat(900));
        let a = shown(&r, Some("ok\n".into()), keep);
        assert!(a.starts_with("ok\n\n(Shortened by rtk."), "{a}");
        assert!(a.contains("900 lines") && a.contains("/tmp/x.txt"), "{a}");
        // Nothing left out: nothing to say. Nowhere to keep it: the usual end of it.
        assert_eq!(shown(&r, None, keep), r.capped());
        assert_eq!(shown(&r, Some("ok".into()), |_| None), r.capped());
        let long = ran(true, &"line\n".repeat(9000));
        let a = shown(&long, None, keep);
        assert!(a.starts_with("…(earlier output cut)") && a.contains("/tmp/x.txt"));
    }

    #[test]
    fn without_a_working_rtk_there_is_no_short_version() {
        let r = ran(false, PHPUNIT);
        assert!(shorten(Path::new("/no/such/rtk"), &r).is_none());
        // A program that fails.
        let git = crate::host::find("git").unwrap();
        assert!(shorten(&git, &r).is_none());
    }

    #[test]
    fn a_run_that_was_stopped_is_not_summed_up() {
        let mut r = ran(false, PHPUNIT);
        r.stopped = Some("stopped after 5 seconds".into());
        assert!(shorten(Path::new("rtk"), &r).is_none());
        assert!(r.capped().ends_with("(stopped after 5 seconds)"));
    }

    /// The real rtk on this computer, on output as each tool prints it: shorter, and what
    /// failed is still there. Needs rtk 1.4 or newer; run with
    /// `cargo test -- --ignored real_rtk`.
    #[test]
    #[ignore]
    fn real_rtk_keeps_what_failed() {
        let PcRtk::Ready { path, .. } = find_rtk() else {
            panic!("{:?}", find_rtk());
        };
        let many = |line: &str| -> String { (0..200).map(|i| format!("{line}{i} ok\n")).collect() };
        let cargo = format!(
            "running 201 tests\n{}test cart::total ... FAILED\n\nfailures:\n\n---- cart::total stdout ----\n\nthread 'cart::total' panicked at src/cart.rs:9:5:\nassertion `left == right` failed: wrong total\n  left: 2\n right: 3\n\n\nfailures:\n    cart::total\n\ntest result: FAILED. 200 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n\nerror: test failed, to rerun pass `--lib`\n",
            many("test cart::t")
        );
        let pytest = format!(
            "============================= test session starts ==============================\nplatform linux -- Python 3.12.1, pytest-8.3.0, pluggy-1.5.0\ncollected 201 items\n\n{}\n=================================== FAILURES ===================================\n__________________________________ test_total __________________________________\n\n    def test_total():\n>       assert 1+1==3, \"wrong total\"\nE       AssertionError: wrong total\nE       assert (1 + 1) == 3\n\ntest_a.py:6: AssertionError\n=========================== short test summary info ============================\nFAILED test_a.py::test_total - AssertionError: wrong total\n======================== 1 failed, 200 passed in 0.15s =========================\n",
            many("test_a.py::test_ok")
        );
        let phpunit = PHPUNIT.replace("...F", &"............\n".repeat(200));
        for (text, wants) in [
            (cargo, "wrong total"),
            (pytest, "wrong total"),
            (phpunit, "testTotal"),
        ] {
            let r = ran(false, &text);
            let short = shorten(&path, &r).unwrap();
            assert!(short.contains(wants), "{short}");
            assert!(
                short.len() * 3 < text.len(),
                "{} of {}",
                short.len(),
                text.len()
            );
        }
    }
}
