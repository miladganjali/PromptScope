//! Opening a terminal in the project folder with the agent already pointed at the logger,
//! and opening files/folders with the system's default app.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

/// A terminal the user can choose on Windows. Elsewhere the system's own is used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Terminal {
    PowerShell,
    Pwsh,
    Cmd,
    GitBash,
    WindowsTerminal,
}

impl Terminal {
    pub const ALL: [Terminal; 5] = [
        Terminal::PowerShell,
        Terminal::Pwsh,
        Terminal::Cmd,
        Terminal::GitBash,
        Terminal::WindowsTerminal,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Terminal::PowerShell => "powershell",
            Terminal::Pwsh => "pwsh",
            Terminal::Cmd => "cmd",
            Terminal::GitBash => "git-bash",
            Terminal::WindowsTerminal => "wt",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Terminal::PowerShell => "Windows PowerShell",
            Terminal::Pwsh => "PowerShell 7",
            Terminal::Cmd => "Command Prompt",
            Terminal::GitBash => "Git Bash",
            Terminal::WindowsTerminal => "Windows Terminal",
        }
    }

    pub fn from_id(id: &str) -> Option<Terminal> {
        Terminal::ALL.into_iter().find(|t| t.id() == id)
    }

    /// The terminals found on this computer (Windows only; elsewhere none to choose).
    /// Looked up once: it runs `where.exe`.
    pub fn available() -> &'static [Terminal] {
        static FOUND: std::sync::OnceLock<Vec<Terminal>> = std::sync::OnceLock::new();
        FOUND.get_or_init(|| {
            if !cfg!(windows) {
                return vec![];
            }
            Terminal::ALL
                .into_iter()
                .filter(|t| t.program().is_some())
                .collect()
        })
    }

    /// The program to start, when it is on this computer.
    fn program(self) -> Option<std::path::PathBuf> {
        match self {
            Terminal::PowerShell => Some("powershell.exe".into()),
            Terminal::Cmd => Some("cmd.exe".into()),
            Terminal::Pwsh => crate::host::find("pwsh"),
            Terminal::WindowsTerminal => crate::host::find("wt"),
            Terminal::GitBash => git_bash(),
        }
    }
}

/// Git for Windows' `bin\bash.exe`: next to the `git` on PATH, or in Program Files.
fn git_bash() -> Option<std::path::PathBuf> {
    let from_path = crate::host::find("git").and_then(|git| {
        // …\Git\cmd\git.exe or …\Git\bin\git.exe
        let root = git.parent()?.parent()?.to_path_buf();
        Some(root.join("bin").join("bash.exe"))
    });
    let program_files = std::env::var_os("ProgramFiles").map(|p| {
        std::path::PathBuf::from(p)
            .join("Git")
            .join("bin")
            .join("bash.exe")
    });
    [from_path, program_files]
        .into_iter()
        .flatten()
        .find(|p| p.is_file())
}

/// Open a new terminal window in `dir` with `env` set, running `command` if given.
/// `terminal` is a `Terminal::id`, used on Windows; unknown or missing: Windows PowerShell.
/// Returns the name of the terminal that was used.
pub fn launch_agent(
    dir: &Path,
    env: &[(String, String)],
    command: Option<&str>,
    terminal: Option<&str>,
) -> Result<String> {
    if !dir.is_dir() {
        bail!("project folder does not exist: {}", dir.display());
    }
    #[cfg(windows)]
    {
        let t = terminal
            .and_then(Terminal::from_id)
            .unwrap_or(Terminal::PowerShell);
        platform::launch(t, dir, env, command)
    }
    #[cfg(not(windows))]
    {
        let _ = terminal;
        platform::launch(dir, env, command)
    }
}

/// Open a file or folder with the default application.
pub fn open_path(path: &Path) -> Result<()> {
    open_target(path.as_os_str())
}

/// Open a web address in the default browser.
pub fn open_url(url: &str) -> Result<()> {
    open_target(std::ffi::OsStr::new(url))
}

/// Windows: the shell's own "open", as a double-click does. (`explorer <url>` opens the
/// Documents folder instead when the address has a `&` in it.)
#[cfg(windows)]
fn open_target(target: &std::ffi::OsStr) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain(Some(0)).collect::<Vec<u16>>();
    let (verb, file) = (wide("open".as_ref()), wide(target));
    // SAFETY: both strings are NUL-terminated and outlive the call; the rest may be null.
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            file.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    // Values above 32 mean success.
    if result as usize <= 32 {
        anyhow::bail!(
            "opening {}: Windows error {}",
            target.to_string_lossy(),
            result as usize
        );
    }
    Ok(())
}

#[cfg(not(windows))]
fn open_target(target: &std::ffi::OsStr) -> Result<()> {
    #[cfg(target_os = "macos")]
    let mut cmd = {
        let mut c = Command::new("open");
        c.arg(target);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = {
        let mut c = Command::new("xdg-open");
        c.arg(target);
        c
    };
    cmd.spawn()
        .with_context(|| format!("opening {}", target.to_string_lossy()))?;
    Ok(())
}

#[cfg(windows)]
mod platform {
    use super::*;
    use std::ffi::OsString;
    use std::os::windows::process::CommandExt;

    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

    /// A PowerShell string literal.
    pub fn ps_quote(v: &str) -> String {
        format!("'{}'", v.replace('\'', "''"))
    }

    /// The script Windows Terminal runs: it may open the tab in a Terminal that is already
    /// running, with that one's environment, so the variables are set in the script. The
    /// script deletes itself and its folder first: the variables can hold the logger's token.
    pub fn wt_script(env: &[(String, String)], command: Option<&str>) -> String {
        let mut s = vec![
            "Remove-Item -LiteralPath (Split-Path $PSCommandPath) -Recurse -Force".to_string(),
        ];
        s.extend(
            env.iter()
                .map(|(k, v)| format!("${{env:{k}}} = {}", ps_quote(v))),
        );
        if let Some(c) = command {
            s.push(c.to_string());
        }
        s.join("\r\n") + "\r\n"
    }

    /// The program and arguments for `terminal`. `script` is the file `wt_script` was
    /// written to (Windows Terminal only).
    pub fn command_for(
        terminal: Terminal,
        program: OsString,
        dir: &Path,
        command: Option<&str>,
        script: Option<&Path>,
    ) -> (OsString, Vec<OsString>) {
        let mut args: Vec<OsString> = vec![];
        let mut add = |a: &str| args.push(a.into());
        match terminal {
            Terminal::PowerShell | Terminal::Pwsh => {
                add("-NoExit");
                if let Some(c) = command {
                    add("-Command");
                    add(c);
                }
            }
            Terminal::Cmd => {
                add("/K");
                if let Some(c) = command {
                    add(c);
                }
            }
            Terminal::GitBash => {
                add("--login");
                add("-i");
                if let Some(c) = command {
                    add("-c");
                    add(&format!("{c}; exec bash --login -i"));
                }
            }
            Terminal::WindowsTerminal => {
                add("-w");
                add("new");
                add("-d");
                args.push(dir.as_os_str().to_owned());
                let mut add = |a: &str| args.push(a.into());
                add("powershell.exe");
                add("-NoExit");
                if let Some(script) = script {
                    add("-ExecutionPolicy");
                    add("Bypass");
                    add("-File");
                    args.push(script.as_os_str().to_owned());
                }
            }
        }
        (program, args)
    }

    pub fn launch(
        terminal: Terminal,
        dir: &Path,
        env: &[(String, String)],
        command: Option<&str>,
    ) -> Result<String> {
        let Some(program) = terminal.program() else {
            bail!(
                "{} was not found on this computer; choose another terminal",
                terminal.label()
            );
        };
        let script =
            if terminal == Terminal::WindowsTerminal && (command.is_some() || !env.is_empty()) {
                // A new folder of our own, so no one else's file is written over.
                let nanos = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or_default();
                let folder = std::env::temp_dir()
                    .join(format!("promptscope-{}-{nanos}", std::process::id()));
                std::fs::create_dir(&folder).context("making a folder for the terminal script")?;
                let path = folder.join("start.ps1");
                std::fs::write(&path, wt_script(env, command))
                    .context("writing the terminal script")?;
                Some(path)
            } else {
                None
            };
        let (program, args) = command_for(
            terminal,
            program.into_os_string(),
            dir,
            command,
            script.as_deref(),
        );
        let mut c = Command::new(&program);
        c.args(&args)
            .current_dir(dir)
            .envs(env.iter().map(|(k, v)| (k, v)));
        if terminal != Terminal::WindowsTerminal {
            c.creation_flags(CREATE_NEW_CONSOLE);
        }
        c.spawn()
            .with_context(|| format!("starting {}", terminal.label()))?;
        Ok(terminal.label().into())
    }
}

#[cfg(unix)]
mod platform {
    use super::*;

    fn sh_quote(v: &str) -> String {
        format!("'{}'", v.replace('\'', "'\\''"))
    }

    fn in_path(name: &str) -> bool {
        std::env::var_os("PATH")
            .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
    }

    /// The shell script run inside the terminal. Env vars are exported in the script as well,
    /// because some terminals (gnome-terminal) start the shell from a server process that
    /// does not inherit our environment.
    pub fn script(dir: &Path, env: &[(String, String)], command: Option<&str>) -> String {
        let mut s: Vec<String> = env
            .iter()
            .map(|(k, v)| format!("export {k}={}", sh_quote(v)))
            .collect();
        s.push(format!("cd {}", sh_quote(&dir.to_string_lossy())));
        if let Some(c) = command {
            s.push(c.to_string());
        }
        s.push("exec \"${SHELL:-bash}\"".into());
        s.join("; ")
    }

    #[cfg(target_os = "macos")]
    pub fn launch(dir: &Path, env: &[(String, String)], command: Option<&str>) -> Result<String> {
        let script = script(dir, env, command)
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        Command::new("osascript")
            .args([
                "-e",
                &format!("tell application \"Terminal\" to do script \"{script}\""),
                "-e",
                "tell application \"Terminal\" to activate",
            ])
            .spawn()
            .context("starting Terminal")?;
        Ok("Terminal".into())
    }

    #[cfg(not(target_os = "macos"))]
    pub fn launch(dir: &Path, env: &[(String, String)], command: Option<&str>) -> Result<String> {
        let script = script(dir, env, command);
        let terminals: &[(&str, &[&str])] = &[
            ("x-terminal-emulator", &["-e"]),
            ("gnome-terminal", &["--"]),
            ("konsole", &["-e"]),
            ("xfce4-terminal", &["-x"]),
            ("kitty", &[]),
            ("alacritty", &["-e"]),
            ("wezterm", &["start", "--"]),
            ("xterm", &["-e"]),
        ];
        for (term, args) in terminals {
            if !in_path(term) {
                continue;
            }
            let mut c = Command::new(term);
            c.args(*args)
                .args(["bash", "-c", &script])
                .current_dir(dir)
                .envs(env.iter().map(|(k, v)| (k, v)));
            if c.spawn().is_ok() {
                return Ok(term.to_string());
            }
        }
        bail!(
            "no terminal emulator found (tried x-terminal-emulator, gnome-terminal, konsole, xfce4-terminal, kitty, alacritty, wezterm, xterm)"
        )
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::Terminal;
    use super::platform::{command_for, wt_script};
    use std::path::Path;

    fn args(t: Terminal, cmd: Option<&str>, script: Option<&Path>) -> Vec<String> {
        command_for(t, "x".into(), Path::new(r"C:\my project"), cmd, script)
            .1
            .into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn each_terminal_runs_the_command_and_stays_open() {
        let c = Some("docker exec -it box sh");
        assert_eq!(
            args(Terminal::PowerShell, c, None),
            ["-NoExit", "-Command", "docker exec -it box sh"]
        );
        assert_eq!(args(Terminal::Pwsh, None, None), ["-NoExit"]);
        assert_eq!(
            args(Terminal::Cmd, c, None),
            ["/K", "docker exec -it box sh"]
        );
        assert_eq!(
            args(Terminal::GitBash, c, None),
            [
                "--login",
                "-i",
                "-c",
                "docker exec -it box sh; exec bash --login -i"
            ]
        );
        assert_eq!(
            args(
                Terminal::WindowsTerminal,
                c,
                Some(Path::new(r"C:\t\start.ps1"))
            ),
            [
                "-w",
                "new",
                "-d",
                r"C:\my project",
                "powershell.exe",
                "-NoExit",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                r"C:\t\start.ps1"
            ]
        );
        for t in Terminal::ALL {
            assert_eq!(Terminal::from_id(t.id()), Some(t));
        }
    }

    #[test]
    fn the_windows_terminal_script_sets_the_variables() {
        let s = wt_script(&[("TOKEN".into(), "it's".into())], Some("claude"));
        assert_eq!(
            s,
            "Remove-Item -LiteralPath (Split-Path $PSCommandPath) -Recurse -Force\r\n${env:TOKEN} = 'it''s'\r\nclaude\r\n"
        );
    }
}

#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn script_exports_env_and_quotes() {
        let s = super::platform::script(
            std::path::Path::new("/tmp/my project"),
            &[("A".into(), "it's".into())],
            Some("claude"),
        );
        assert_eq!(
            s,
            "export A='it'\\''s'; cd '/tmp/my project'; claude; exec \"${SHELL:-bash}\""
        );
    }
}
