//! A program and everything it starts, as one group that ends together.
//!
//! Killing only the program PromptScope started is not enough: `npx` and `yarn` are scripts
//! that start Node, which starts more, and those go on when their parent is gone. A test
//! runner whose workers start the test runner again fills the memory within a minute and
//! freezes the computer. So on Windows each group is a job object: the system ends all of it
//! when the group is dropped, also when PromptScope itself crashes. The runs that agents
//! start are also in one job together, the `Budget`, which holds all of them to limits. On
//! Linux and macOS a group is a process group, without limits.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// What the runs of a budget may use at most together (enforced on Windows).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    pub processes: u32,
    pub memory: u64,
}

const GB: u64 = 1 << 30;
/// More than builds and browser tests start, far fewer than freeze a computer.
const MAX_PROCESSES: u32 = 200;
/// How much of the processors the runs may use, in percent.
#[cfg(windows)]
const MAX_CPU: u32 = 80;
/// With less memory free than this, no run starts next to others.
const ROOM: u64 = 2 * GB;

impl Limits {
    /// Most of the memory that is free, so the rest of the computer keeps working.
    fn with_free_memory(free: u64) -> Self {
        Self {
            processes: MAX_PROCESSES,
            memory: (free / 4 * 3).max(4 * GB),
        }
    }
}

/// What all runs that agents start share, so that several at once cannot take the whole
/// computer either. It lives as long as one of them does.
pub struct Budget {
    #[cfg(windows)]
    job: Option<job::Job>,
    limits: Mutex<Limits>,
}

static RUNS: Mutex<Weak<Budget>> = Mutex::new(Weak::new());

impl Budget {
    /// The budget for a run that starts now. `Err` says why there is no room for it.
    pub fn for_run() -> Result<Arc<Self>, String> {
        Self::shared(&RUNS, memory().map(|m| m.free))
    }

    /// The budget in `slot` while runs use it, else a new one. More free memory than before
    /// raises its limit; less does not lower it, since the runs themselves use some.
    fn shared(slot: &Mutex<Weak<Self>>, free: Option<u64>) -> Result<Arc<Self>, String> {
        let limits = Limits::with_free_memory(free.unwrap_or(0));
        let mut slot = slot.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(b) = slot.upgrade() {
            if let Some(free) = free.filter(|f| *f < ROOM) {
                return Err(format!(
                    "Not started: other runs are still going, and only {:.1} GB of memory is free on the user's computer. Wait for them to end, or stop background runs you no longer need (host_output lists them, host_stop stops one). Do not try again at once.",
                    gb(free)
                ));
            }
            b.raise(limits);
            return Ok(b);
        }
        let b = Arc::new(Self::new(limits));
        *slot = Arc::downgrade(&b);
        Ok(b)
    }

    fn new(limits: Limits) -> Self {
        Self {
            #[cfg(windows)]
            job: job::Job::new(Some(limits)),
            limits: Mutex::new(limits),
        }
    }

    fn limits(&self) -> Limits {
        *self.limits.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn raise(&self, to: Limits) {
        let mut now = self.limits.lock().unwrap_or_else(|e| e.into_inner());
        if to.memory > now.memory {
            #[cfg(windows)]
            if !self.job.as_ref().is_some_and(|j| j.limit(Some(to))) {
                return;
            }
            *now = to;
        }
    }

    /// The most memory its runs used at once, and how many processes they have now.
    fn used(&self) -> Option<(u64, u32)> {
        #[cfg(windows)]
        return self.job.as_ref()?.used();
        #[cfg(not(windows))]
        None
    }
}

pub struct Group {
    pid: u32,
    /// `None` if Windows refused the job: then ending it falls back to `taskkill`.
    #[cfg(windows)]
    job: Option<job::Job>,
    /// Given back when the group ends, not when it is dropped: a background run stays listed.
    budget: Mutex<Option<Arc<Budget>>>,
    /// The most memory the budget's runs had used when this one started.
    peak_before: u64,
    ended: AtomicBool,
}

impl Group {
    /// The group of a program that was just started. On Unix it must have been started in a
    /// process group of its own. With a `budget` it shares that budget's limits, and gives way
    /// to the user's own programs.
    pub fn of(
        pid: u32,
        #[cfg(windows)] process: std::os::windows::io::RawHandle,
        budget: Option<Arc<Budget>>,
    ) -> Self {
        let peak_before = budget
            .as_ref()
            .and_then(|b| b.used())
            .map_or(0, |(memory, _)| memory);
        Self {
            pid,
            #[cfg(windows)]
            job: {
                // The shared job first: the group's own job is then nested in it.
                if let Some(shared) = budget.as_ref().and_then(|b| b.job.as_ref()) {
                    shared.add(process);
                }
                job::Job::new(None).filter(|j| j.add(process))
            },
            budget: Mutex::new(budget),
            peak_before,
            ended: AtomicBool::new(false),
        }
    }

    pub fn of_child(child: &std::process::Child, budget: Option<Arc<Budget>>) -> Self {
        Self::of(
            child.id(),
            #[cfg(windows)]
            std::os::windows::io::AsRawHandle::as_raw_handle(child),
            budget,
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
        self.budget.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    /// Why a failed run may have failed: a limit the runs came up against. Ask before `kill`.
    pub fn limit_reached(&self) -> Option<String> {
        let budget = self.budget.lock().unwrap_or_else(|e| e.into_inner());
        let budget = budget.as_ref()?;
        let limits = budget.limits();
        let (memory, processes) = budget.used()?;
        if processes >= limits.processes {
            return Some(format!(
                "the runs on this computer had {processes} processes at once, the most PromptScope allows them together. Something may start itself again and again (for example a test runner started from `node -e`): do not repeat it unchanged"
            ));
        }
        (memory > self.peak_before && memory >= limits.memory / 10 * 9).then(|| {
            format!(
                "the runs on this computer used up the {:.1} GB of memory PromptScope allows them together. Use fewer workers, and run one heavy thing at a time",
                gb(limits.memory)
            )
        })
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

/// This computer's memory, in bytes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Memory {
    pub total: u64,
    pub free: u64,
}

pub fn gb(bytes: u64) -> f64 {
    bytes as f64 / GB as f64
}

/// `None` where PromptScope cannot tell (macOS).
#[cfg(windows)]
pub fn memory() -> Option<Memory> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: `m` is a valid MEMORYSTATUSEX with its size set.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(Memory {
        total: m.ullTotalPhys,
        free: m.ullAvailPhys,
    })
}

#[cfg(not(windows))]
pub fn memory() -> Option<Memory> {
    parse_meminfo(&std::fs::read_to_string("/proc/meminfo").ok()?)
}

/// Linux's `/proc/meminfo`: lines such as `MemAvailable:   12345 kB`.
#[cfg(any(test, not(windows)))]
fn parse_meminfo(text: &str) -> Option<Memory> {
    let value = |name: &str| {
        let line = text.lines().find_map(|l| l.strip_prefix(name))?;
        Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
    };
    Some(Memory {
        total: value("MemTotal:")?,
        free: value("MemAvailable:")?,
    })
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};

    use windows_sys::Win32::System::JobObjects::*;
    use windows_sys::Win32::System::Threading::BELOW_NORMAL_PRIORITY_CLASS;

    use super::{Limits, MAX_CPU};

    /// A job object. Closing its last handle ends the processes in it.
    pub struct Job {
        handle: OwnedHandle,
    }

    impl Job {
        /// A new, empty job. With `limits` it also gets a lower priority and a CPU limit.
        pub fn new(limits: Option<Limits>) -> Option<Self> {
            // SAFETY: no attributes and no name; the handle is checked and then owned.
            let handle = unsafe {
                let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if h.is_null() {
                    return None;
                }
                OwnedHandle::from_raw_handle(h)
            };
            let job = Self { handle };
            if !job.limit(limits) {
                return None;
            }
            if limits.is_some() {
                // Windows refuses this on some servers: the other limits still hold then.
                job.set(
                    JobObjectCpuRateControlInformation,
                    &JOBOBJECT_CPU_RATE_CONTROL_INFORMATION {
                        ControlFlags: JOB_OBJECT_CPU_RATE_CONTROL_ENABLE
                            | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP,
                        // In hundredths of a percent.
                        Anonymous: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION_0 {
                            CpuRate: MAX_CPU * 100,
                        },
                    },
                );
            }
            Some(job)
        }

        /// Set its limits. In any case closing the job ends what is in it.
        pub fn limit(&self, limits: Option<Limits>) -> bool {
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
            self.set(JobObjectExtendedLimitInformation, &info)
        }

        /// Put a process in it. What the process starts from now on is in it too.
        pub fn add(&self, process: RawHandle) -> bool {
            // SAFETY: both handles are open.
            unsafe { AssignProcessToJobObject(self.handle.as_raw_handle(), process) != 0 }
        }

        /// `T` must be the structure of `class`.
        fn set<T>(&self, class: JOBOBJECTINFOCLASS, info: &T) -> bool {
            // SAFETY: the handle is open, and `info` is what this class expects.
            unsafe {
                SetInformationJobObject(
                    self.handle.as_raw_handle(),
                    class,
                    (&raw const *info).cast(),
                    size_of::<T>() as u32,
                ) != 0
            }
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
    fn runs_get_most_of_the_free_memory() {
        assert_eq!(Limits::with_free_memory(16 * GB).memory, 12 * GB);
        // Never so little that small builds fail.
        assert_eq!(Limits::with_free_memory(GB).memory, 4 * GB);
    }

    #[test]
    fn runs_at_the_same_time_share_one_budget() {
        let slot = Mutex::new(Weak::new());
        let first = Budget::shared(&slot, Some(8 * GB)).unwrap();
        let second = Budget::shared(&slot, Some(4 * GB)).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(first.limits().memory, 6 * GB, "less free does not lower it");
        Budget::shared(&slot, Some(16 * GB)).unwrap();
        assert_eq!(first.limits().memory, 12 * GB, "more free raises it");
        let e = Budget::shared(&slot, Some(GB)).err().unwrap();
        assert!(e.contains("only 1.0 GB") && e.contains("host_stop"), "{e}");
        // Where the free memory is not known, runs are not refused.
        assert!(Budget::shared(&slot, None).is_ok());
        drop((first, second));
        // Alone, a run always starts, with what is free now.
        let next = Budget::shared(&slot, Some(GB)).unwrap();
        assert_eq!(next.limits().memory, 4 * GB);
    }

    #[test]
    fn linux_memory_is_read() {
        let m = parse_meminfo("MemTotal:  2048 kB\nMemFree: 1 kB\nMemAvailable:  1024 kB\n");
        assert_eq!(
            m,
            Some(Memory {
                total: 2 << 20,
                free: 1 << 20
            })
        );
        assert_eq!(parse_meminfo("MemTotal: 5 kB\n"), None);
    }

    /// Programs that start copies without end stay at the limit together, and each group ends
    /// without the other.
    #[cfg(windows)]
    #[test]
    fn processes_are_limited_together_and_end_apart() {
        use std::os::windows::process::CommandExt;
        let budget = Arc::new(Budget::new(Limits {
            processes: 6,
            memory: GB,
        }));
        let start = |command: &str| {
            // Waits a second first, so it is in the job before it starts the others.
            let child = std::process::Command::new("cmd.exe")
                .raw_arg(format!("/C ping -n 2 127.0.0.1 >nul & {command}"))
                .creation_flags(0x0800_0000)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
            let group = Group::of_child(&child, Some(budget.clone()));
            (child, group)
        };
        let of = |g: &Group| g.job.as_ref().expect("a job").used().unwrap().1;
        let all = || budget.used().unwrap().1;
        let begin = std::time::Instant::now();
        let wait = |done: &dyn Fn() -> bool| {
            while !done() && begin.elapsed().as_secs() < 40 {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        };
        let (mut quiet, one) = start("ping -n 61 127.0.0.1 >nul");
        // By then it is past the first ping: cmd, ping and Windows' console host.
        std::thread::sleep(std::time::Duration::from_secs(3));
        let calm = of(&one);
        assert!((2..=3).contains(&calm), "{calm}");
        let (mut many, two) = start(
            "(for /L %i in (1,1,8) do start /b ping -n 61 127.0.0.1 >nul 2>nul) & ping -n 61 127.0.0.1 >nul",
        );
        wait(&|| all() >= 6);
        // Until all tries are over.
        std::thread::sleep(std::time::Duration::from_secs(3));
        // The limit, and a console host for each run, which Windows does not count. With a
        // limit for each run there would be 10, without one 14.
        let together = all();
        assert!((6..=8).contains(&together), "{together}");
        assert_eq!((of(&one), of(&two)), (calm, together - calm));
        assert!(two.limit_reached().unwrap().contains("processes at once"));
        two.kill();
        many.wait().unwrap();
        wait(&|| of(&two) == 0);
        assert_eq!((of(&one), of(&two)), (calm, 0));
        one.kill();
        quiet.wait().unwrap();
        wait(&|| all() == 0);
        assert_eq!(all(), 0);
        assert_eq!(Arc::strong_count(&budget), 1, "ended groups gave it back");
    }
}
