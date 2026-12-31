//! A Linux DSH_BIN launcher may be a shell that waits for the real service.
//! The supervisor leads a private process group and holds the profile lease.
//! The desktop can take over that same group if its supervisor dies.
use std::{
    env, io,
    os::unix::process::CommandExt,
    process::{ChildStderr, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

const GRACE: Duration = Duration::from_secs(2);
pub const FLAG: &str = "--supervise-harness";

fn adopt_orphans() -> io::Result<()> {
    // SAFETY: PR_SET_CHILD_SUBREAPER takes an integer flag, no pointers.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

// A stopped foreground service cannot flush its session log until it
// resumes. Queue TERM first, then wake only the private group we own.
fn terminate(group: libc::pid_t) {
    // SAFETY: both callers keep the session leader alive or waitable.
    unsafe {
        libc::kill(-group, libc::SIGTERM);
        libc::kill(-group, libc::SIGCONT);
    }
}

// Reap only children in our private group. A live child is also a guarantee
// that the group ID cannot be reused before the next wait.
fn reap(group: libc::pid_t, mut exited: impl FnMut(libc::pid_t)) -> io::Result<bool> {
    loop {
        // SAFETY: the negative process group selects only our own children.
        match unsafe { libc::waitpid(-group, std::ptr::null_mut(), libc::WNOHANG) } {
            0 => return Ok(false),
            -1 => {
                let error = io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::ECHILD) => return Ok(true),
                    Some(libc::EINTR) => continue,
                    _ => return Err(error),
                }
            }
            pid => exited(pid),
        }
    }
}

// One thread owns waitpid for the entire group. The desktop can ask it to
// stop the supervisor but must never signal its PID after it has been reaped.
pub struct Group {
    leader: Arc<Mutex<Option<libc::pid_t>>>,
    watcher: thread::JoinHandle<io::Result<()>>,
}

impl Group {
    pub fn spawn(mut command: Command) -> io::Result<(Self, ChildStdout, ChildStderr)> {
        adopt_orphans()?;
        let leader = Arc::new(Mutex::new(None));
        let live = leader.clone();
        let (ready, rx) = mpsc::sync_channel(0);
        let watcher = thread::Builder::new().spawn(move || {
            let spawned = command.spawn();
            drop(command);
            let mut child = match spawned {
                Ok(child) => child,
                Err(error) => {
                    let _ = ready.send(Err(error));
                    return Ok(());
                }
            };
            let pid = child.id();
            *live.lock().unwrap() = Some(pid as libc::pid_t);
            // This thread stays alive for PR_SET_PDEATHSIG. Transfer just the
            // output pipes to the Host, never a second handle for waiting.
            let pipes = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
            if ready.send(Ok(pipes)).is_err() {
                let _ = child.kill();
            }
            watch(pid, &live)
        })?;
        let (stdout, stderr) = rx.recv().map_err(io::Error::other)??;
        Ok((Self { leader, watcher }, stdout, stderr))
    }

    pub fn stopped(&self) -> bool {
        self.watcher.is_finished()
    }

    pub fn draining(&self) -> bool {
        !self.stopped() && self.leader.lock().unwrap().is_none()
    }

    fn signal(&self, signal: libc::c_int) {
        if let Some(pid) = *self.leader.lock().unwrap() {
            // SAFETY: the watcher cannot reap the leader under this lock.
            unsafe { libc::kill(pid, signal) };
        }
    }

    pub fn stop(self) {
        self.signal(libc::SIGTERM);
        for _ in 0..60 {
            if self.stopped() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        self.signal(libc::SIGKILL);
        if let Ok(Err(error)) = self.watcher.join() {
            eprintln!("等待 Harness 退出失败 · {error}");
        }
    }
}

fn watch(pid: u32, live: &Mutex<Option<libc::pid_t>>) -> io::Result<()> {
    loop {
        // SAFETY: waitid writes to this local siginfo. WNOWAIT pins the
        // leader until we disable further signals from stop().
        let result = unsafe {
            let mut info = std::mem::zeroed();
            libc::waitid(libc::P_PID, pid, &mut info, libc::WEXITED | libc::WNOWAIT)
        };
        if result == 0 {
            break;
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            *live.lock().unwrap() = None;
            return Err(error);
        }
    }
    *live.lock().unwrap() = None;
    // A crashed supervisor can leave a shell, Node or helpers behind.
    // The desktop has now adopted them. Let the service flush before KILL.
    let group = pid as libc::pid_t;
    terminate(group);
    let deadline = Instant::now() + GRACE;
    while !reap(group, |_| {})? {
        if Instant::now() >= deadline {
            // SAFETY: reap found an unreaped child in our private group.
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
        thread::sleep(Duration::from_millis(25));
    }
    Ok(())
}

fn force_children(group: libc::pid_t) -> io::Result<()> {
    // A group-wide SIGKILL would kill the lease holder itself. Kill direct
    // children, then repeat for descendants adopted from them. No other thread
    // in this helper waits on children, so their PIDs stay pinned.
    for child in std::fs::read_to_string("/proc/thread-self/children")?
        .split_whitespace()
        .filter_map(|s| s.parse::<libc::pid_t>().ok())
    {
        // SAFETY: target only a child still belonging to our group.
        unsafe {
            if libc::getpgid(child) == group {
                libc::kill(child, libc::SIGKILL);
            }
        }
    }
    Ok(())
}

pub fn run(mut command: Command) -> anyhow::Result<()> {
    anyhow::ensure!(env::var_os("DSH_BIN").is_some(), "缺少 DSH_BIN");
    let group = std::process::id() as libc::pid_t;
    // SAFETY: getsid(0) queries our session. Only supervise a private session.
    anyhow::ensure!(unsafe { libc::getsid(0) } == group, "缺少独立进程组");
    adopt_orphans()?;
    // Both a normal desktop shutdown and PR_SET_PDEATHSIG deliver SIGTERM.
    // Block it before spawning so that even a shutdown during exec is handled.
    // SAFETY: This helper is single-threaded. Initialize the signal set before
    // use, and restore delivery in the child with async-signal-safe operations.
    let signals = unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGCHLD);
        if libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error().into());
        }
        command.pre_exec(move || {
            if libc::sigprocmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
            if libc::getppid() != group {
                return Err(io::Error::from_raw_os_error(libc::ESRCH));
            }
            Ok(())
        });
        set
    };
    let child = command
        .args(env::args_os().skip(2))
        .stdin(Stdio::null())
        .spawn()?;
    let mut deadline = None;
    loop {
        if let Some(until) = deadline {
            thread::sleep(Duration::from_millis(25));
            if Instant::now() >= until {
                force_children(group)?;
            }
            if reap(group, |_| {})? {
                return Ok(());
            }
            continue;
        }
        let mut received = 0;
        // SAFETY: signals is the blocked set initialized above.
        let error = unsafe { libc::sigwait(&signals, &mut received) };
        let mut stop = error != 0 || received == libc::SIGTERM;
        if reap(group, |pid| stop |= pid as u32 == child.id())? {
            return Ok(());
        }
        if stop {
            // A finished foreground command can leave long-running helpers.
            // Bound their lifetime even if nobody closed the window. SIGTERM
            // stays blocked in this supervisor while the group drains.
            let grace = if received == libc::SIGTERM {
                GRACE
            } else {
                // Only helpers remain. Finish before the first restart check.
                Duration::from_millis(500)
            };
            deadline = Some(Instant::now() + grace);
            terminate(group);
        }
    }
}
