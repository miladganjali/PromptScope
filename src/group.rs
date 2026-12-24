//! A program and everything it starts, as one group that ends together.
//!
//! Killing only the program PromptScope started is not enough: `npx` and `yarn` are scripts
//! that start Node, which starts more, and those go on when their parent is gone. A test
//! runner whose workers start the test runner again fills the memory within a minute and
//! freezes the computer. So on Windows each group is a job object: the system ends all of it
//! when the group is dropped, also when PromptScope itself crashes, and holds runs that
//! agents start to limits. On Linux and macOS it is a process group, without limits.

use std::sync::atomic::{AtomicBool, Ordering};

/// What a group may use at most (enforced on Windows).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub processes: u32,
    pub memory: u64,
}

const GB: u64 = 1 << 30;
/// More than builds and browser tests start, far fewer than freeze a computer.
const MAX_PROCESSES: u32 = 200;

impl Limits {
    /// For a run an agent starts now: most of the memory that is free, so the rest of the
    /// computer keeps working.
    pub fn for_run() -> Self {
        Self::with_free_memory(free_memory())
    }

    fn with_free_memory(free: u64) -> Self {
        Self {
            processes: MAX_PROCESSES,
            memory: (free / 4 * 3).max(4 * GB),
        }
    }
}

pub struct Group {
    pid: u32,
    /// `None` if Windows refused the job: then ending it falls back to `taskkill`.
    #[cfg(windows)]
    job: Option<job::Job>,
    limits: Option<Limits>,
    ended: AtomicBool,
}

impl Group {
    /// The group of a program that was just started. On Unix it must have been started in a
    /// process group of its own. With `limits` it also gives way to the user's own programs.
    pub fn of(
        pid: u32,
        #[cfg(windows)] process: std::os::windows::io::RawHandle,
        limits: Option<Limits>,
    ) -> Self {
        Self {
            pid,
            #[cfg(windows)]
            job: job::Job::with(process, limits),
            limits,
            ended: AtomicBool::new(false),
        }
    }

    pub fn of_child(child: &std::process::Child, limits: Option<Limits>) -> Self {
        Self::of(
            child.id(),
            #[cfg(windows)]
            std::os::windows::io::AsRawHandle::as_raw_handle(child),
            limits,
        )
    }

    /// End every process in it. The first call counts: later the number may be another's.
    pub fn kill(&self) {
        if self.ended.swap(true, Ordering::SeqCst) {
            return;
        }
        #[cfg(windows)]
        match &self.job {
            Some(j) => j.kill(),
            None => {
                use std::os::windows::process::CommandExt;
                let _ = std::process::Command::new("taskkill")
                    .args(["/T", "/F", "/PID", &self.pid.to_string()])
                    .creation_flags(0x0800_0000)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        }
        #[cfg(unix)]
        {
            let _ = std::process::Command::new("kill")
                .args(["-KILL", "--", &format!("-{}", self.pid)])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }

    /// Why a failed run may have failed: a limit it came up against.
    pub fn limit_reached(&self) -> Option<String> {
        let limits = self.limits?;
        #[cfg(windows)]
        let (memory, processes) = self.job.as_ref()?.used()?;
        #[cfg(not(windows))]
        let (memory, processes) = (0, 0);
        if processes >= limits.processes {
            return Some(format!(
                "it had {processes} processes at once, the most PromptScope allows a run. Something may start itself again and again (for example a test runner started from `node -e`): do not repeat it unchanged"
            ));
        }
        (memory >= limits.memory / 10 * 9).then(|| {
            format!(
                "it used up the {:.1} GB of memory PromptScope allows this run (most of what was free when it started). Use fewer workers, or run it when more is free",
                limits.memory as f64 / GB as f64
            )
        })
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

#[cfg(windows)]
fn free_memory() -> u64 {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `m` is a valid MEMORYSTATUSEX with its size set.
    if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
        return 0;
    }
    m.ullAvailPhys
}

#[cfg(not(windows))]
fn free_memory() -> u64 {
    0 // Limits are not enforced here.
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

    use windows_sys::Win32::System::JobObjects::*;
    use windows_sys::Win32::System::Threading::BELOW_NORMAL_PRIORITY_CLASS;

    use super::Limits;

    /// A job object. Closing its last handle ends the processes in it.
    pub struct Job {
        handle: OwnedHandle,
    }

    impl Job {
        /// A new job with this process in it. What the process starts from now on is in it too.
        pub fn with(process: RawHandle, limits: Option<Limits>) -> Option<Self> {
            // SAFETY: no attributes and no name; the handle is checked and then owned.
            let handle = unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h.is_null() {
                    return None;
                }
                OwnedHandle::from_raw_handle(h)
            };
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            if let Some(l) = limits {
                info.BasicLimitInformation.LimitFlags |= JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                    | JOB_OBJECT_LIMIT_JOB_MEMORY
                    | JOB_OBJECT_LIMIT_PRIORITY_CLASS;
                info.BasicLimitInformation.ActiveProcessLimit = l.processes;
                info.BasicLimitInformation.PriorityClass = BELOW_NORMAL_PRIORITY_CLASS;
                info.JobMemoryLimit = l.memory as usize;
            }
            // SAFETY: both handles are open, and `info` is what this class expects.
            let ok = unsafe {
                SetInformationJobObject(
                    handle.as_raw_handle(),
                    JobObjectExtendedLimitInformation,
                    (&raw const info).cast(),
                    size_of_val(&info) as u32,
                ) != 0
                    && AssignProcessToJobObject(handle.as_raw_handle(), process) != 0
            };
            ok.then_some(Self { handle })
        }

        pub fn kill(&self) {
            // SAFETY: the handle is open.
            unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) };
        }

        /// The most memory it used at once, and how many processes it has now.
        pub fn used(&self) -> Option<(u64, u32)> {
            let limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION =
                self.query(JobObjectExtendedLimitInformation)?;
            let count: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION =
                self.query(JobObjectBasicAccountingInformation)?;
            Some((limits.PeakJobMemoryUsed as u64, count.ActiveProcesses))
        }

        /// `T` must be the structure of `class`.
        fn query<T: Default>(&self, class: JOBOBJECTINFOCLASS) -> Option<T> {
            let mut out = T::default();
            // SAFETY: the handle is open, and `out` has the size given.
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle.as_raw_handle(),
                    class,
                    (&raw mut out).cast(),
                    size_of::<T>() as u32,
                    std::ptr::null_mut(),
                )
            };
            (ok != 0).then_some(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_gets_most_of_the_free_memory() {
        assert_eq!(Limits::with_free_memory(16 * GB).memory, 12 * GB);
        // Never so little that small builds fail.
        assert_eq!(Limits::with_free_memory(GB).memory, 4 * GB);
    }

    /// A program that starts copies without end stays at the limit, and all of it ends.
    #[cfg(windows)]
    #[test]
    fn processes_are_limited_and_end_together() {
        use std::os::windows::process::CommandExt;
        let limits = Limits {
            processes: 4,
            memory: GB,
        };
        // Waits a second first, so it is in the job before it starts the others.
        let mut child = std::process::Command::new("cmd.exe")
            .raw_arg("/C ping -n 2 127.0.0.1 >nul & (for /L %i in (1,1,8) do start /b ping -n 61 127.0.0.1 >nul 2>nul) & ping -n 61 127.0.0.1 >nul")
            .creation_flags(0x0800_0000)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let g = Group::of_child(&child, Some(limits));
        let used = || g.job.as_ref().expect("a job").used().unwrap().1;
        let start = std::time::Instant::now();
        while used() < 4 && start.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        // Windows counts a refused process until it is gone: look when all tries are over.
        std::thread::sleep(std::time::Duration::from_secs(1));
        while used() != 4 && start.elapsed().as_secs() < 20 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(used(), 4);
        assert!(g.limit_reached().unwrap().contains("4 processes"));
        g.kill();
        child.wait().unwrap();
        while used() > 0 && start.elapsed().as_secs() < 30 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(used(), 0);
    }
}
