//! Linux DSH_BIN can be a foreground script that waits for the real service.
//! Keep the lease in this process until the script and its group have exited.
use std::{
    env, io,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub const FLAG: &str = "--supervise-harness";

pub fn run(mut command: Command) -> anyhow::Result<()> {
    anyhow::ensure!(env::var_os("DSH_BIN").is_some(), "缺少 DSH_BIN");
    // Both a normal desktop shutdown and PR_SET_PDEATHSIG deliver SIGTERM.
    // Block it before spawning so that even a shutdown during exec is handled.
    // SAFETY: This helper is single-threaded. Initialize the signal set before
    // use, and restore delivery in the child with an async-signal-safe call.
    let signals = unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGTERM);
        libc::sigaddset(&mut set, libc::SIGCHLD);
        if libc::sigprocmask(libc::SIG_BLOCK, &set, std::ptr::null_mut()) != 0
            || libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0
        {
            return Err(io::Error::last_os_error().into());
        }
        command.pre_exec(move || {
            if libc::sigprocmask(libc::SIG_UNBLOCK, &set, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
        set
    };
    let child = command
        .args(env::args_os().skip(2))
        .stdin(Stdio::null())
        .process_group(0)
        .spawn()?;
    let group = -(child.id() as libc::pid_t);
    let mut deadline = None;
    loop {
        let signal = if let Some(until) = deadline {
            thread::sleep(Duration::from_millis(25));
            if Instant::now() >= until {
                libc::SIGKILL
            } else {
                0
            }
        } else {
            let mut received = 0;
            // SAFETY: signals is the blocked set initialized above.
            let error = unsafe { libc::sigwait(&signals, &mut received) };
            if error != 0 || received == libc::SIGTERM {
                deadline = Some(Instant::now() + Duration::from_secs(2));
                libc::SIGTERM
            } else {
                0
            }
        };
        if signal != 0 {
            // SAFETY: Target only the group created above. Its leader or an
            // adopted child is still waitable, pinning the group ID.
            unsafe { libc::kill(group, signal) };
        }
        // SIGCHLD can cover several exits. If the shell died first, the
        // subreaper adopts its Node process, including while it flushes logs.
        loop {
            // SAFETY: A negative group ID waits only for our own group children.
            match unsafe { libc::waitpid(group, std::ptr::null_mut(), libc::WNOHANG) } {
                0 => break,
                -1 => {
                    let error = io::Error::last_os_error();
                    match error.raw_os_error() {
                        Some(libc::ECHILD) => return Ok(()),
                        Some(libc::EINTR) => continue,
                        _ => return Err(error.into()),
                    }
                }
                _ => (),
            }
        }
    }
}
