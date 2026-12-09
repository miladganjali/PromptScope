//! Opening a terminal in the project folder with the agent already pointed at the logger,
//! and opening files/folders with the system's default app.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

/// Open a new terminal window in `dir` with `env` set, running `command` if given.
/// Returns the name of the terminal that was used.
pub fn launch_agent(dir: &Path, env: &[(String, String)], command: Option<&str>) -> Result<String> {
    if !dir.is_dir() {
        bail!("project folder does not exist: {}", dir.display());
    }
    platform::launch(dir, env, command)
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
    use std::os::windows::process::CommandExt;

    const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

    pub fn launch(dir: &Path, env: &[(String, String)], command: Option<&str>) -> Result<String> {
        let mut c = Command::new("powershell.exe");
        c.arg("-NoExit");
        if let Some(cmd) = command {
            c.args(["-Command", cmd]);
        }
        c.current_dir(dir)
            .envs(env.iter().map(|(k, v)| (k, v)))
            .creation_flags(CREATE_NEW_CONSOLE);
        c.spawn().context("starting powershell.exe")?;
        Ok("PowerShell".into())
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
