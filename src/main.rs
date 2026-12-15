use clap::Parser;
use promptscope::cli::{Cli, Cmd, list_agents, render_file, run, sandbox};

fn main() -> anyhow::Result<()> {
    let cli = Cli::parse();
    match cli.command {
        None | Some(Cmd::Gui) => {
            hide_console_if_double_clicked();
            promptscope::gui::run()
        }
        Some(Cmd::Run(args)) => run(args),
        Some(Cmd::Agents) => {
            list_agents();
            Ok(())
        }
        Some(Cmd::Render { file }) => render_file(file),
        Some(Cmd::Usage(args)) => promptscope::cli::usage(args),
        Some(Cmd::Cleanup(args)) => {
            if args.uninstall {
                // Started by the installer: no console window behind the dialogs.
                hide_console_if_double_clicked();
            }
            promptscope::cli::cleanup(args)
        }
        Some(Cmd::Sandbox { action }) => sandbox(action),
        Some(Cmd::Accounts { action }) => promptscope::cli::accounts(action),
        Some(Cmd::Plugins { action }) => promptscope::cli::plugins(action),
    }
}

/// On Windows, a double-clicked promptscope.exe would show an empty console behind the window.
/// Hide it, but keep it when started from a terminal (where the console is shared).
#[cfg(windows)]
fn hide_console_if_double_clicked() {
    use windows_sys::Win32::System::Console::{
        FreeConsole, GetConsoleProcessList, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE,
        SetStdHandle,
    };
    let mut ids = [0u32; 2];
    // SAFETY: we pass a valid buffer and its length.
    let n = unsafe { GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) };
    if n == 1 {
        // SAFETY: detaching from our own console and clearing our std handles have no other
        // preconditions. The old handles point at the console we just left; a terminal started
        // later would inherit them and fail to start ("The handle is invalid" / os error 50).
        unsafe {
            FreeConsole();
            for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
                SetStdHandle(id, std::ptr::null_mut());
            }
        }
    }
}

#[cfg(not(windows))]
fn hide_console_if_double_clicked() {}
