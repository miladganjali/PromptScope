use clap::Parser;
use promptscope::cli::{Cli, Cmd, list_agents, render_file, run};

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
    }
}

/// On Windows, a double-clicked promptscope.exe would show an empty console behind the window.
/// Hide it, but keep it when started from a terminal (where the console is shared).
#[cfg(windows)]
fn hide_console_if_double_clicked() {
    use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
    let mut ids = [0u32; 2];
    // SAFETY: we pass a valid buffer and its length.
    let n = unsafe { GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) };
    if n == 1 {
        // SAFETY: detaching from our own console has no other preconditions.
        unsafe { FreeConsole() };
    }
}

#[cfg(not(windows))]
fn hide_console_if_double_clicked() {}
