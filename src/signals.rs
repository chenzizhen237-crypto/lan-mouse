//! Signals which were blocked by whoever started this process.

use std::{io, mem::MaybeUninit, ptr};

/// Unblocks all signals for this thread, and for the threads and processes it
/// starts from now on.
///
/// The set of blocked signals is inherited from the thread that started this
/// process. The worker threads of macOS (Grand Central Dispatch), from which the
/// GPUI frontend starts the daemon, block almost all of them: SIGINT and SIGTERM
/// would stay pending forever, and without SIGCHLD the exit of a hook command
/// could go unnoticed.
///
/// To be called on the main thread before anything relies on signals.
pub fn unblock_all() -> io::Result<()> {
    let mut none = MaybeUninit::uninit();
    // SAFETY: `sigemptyset` initializes the set
    let error = unsafe {
        libc::sigemptyset(none.as_mut_ptr());
        libc::pthread_sigmask(libc::SIG_SETMASK, none.as_ptr(), ptr::null_mut())
    };
    match error {
        0 => Ok(()),
        e => Err(io::Error::from_raw_os_error(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env,
        os::unix::process::ExitStatusExt,
        process::{Child, Command, ExitStatus, Stdio},
        thread,
        time::{Duration, Instant},
    };

    const CHILD_VAR: &str = "LAN_MOUSE_TEST_UNBLOCK_SIGNALS";

    /// Starts it like a worker thread of macOS does, on every system.
    fn spawn_with_blocked_signals(mut command: Command) -> Child {
        thread::spawn(move || {
            let mut all = MaybeUninit::uninit();
            // SAFETY: `sigfillset` initializes the set, and only this thread is
            // affected by it. SIGINT may be ignored if the tests run in the
            // background, which would be inherited, so its default is restored.
            unsafe {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::sigfillset(all.as_mut_ptr());
                libc::pthread_sigmask(libc::SIG_SETMASK, all.as_ptr(), ptr::null_mut());
            }
            command.stdout(Stdio::null()).spawn().unwrap()
        })
        .join()
        .unwrap()
    }

    /// Its status if it exits within `timeout` after SIGINT, otherwise it is
    /// killed.
    fn interrupt(mut child: Child, timeout: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().unwrap() {
                return Some(status);
            }
            // Repeated, because macOS assigns a signal which all threads block to
            // the main thread. In the test program below only another thread
            // unblocks them, so it would never get one that arrived too early.
            // SAFETY: not waited for yet, so the pid is still its own
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
            thread::sleep(Duration::from_millis(10));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        None
    }

    #[test]
    fn child_of_a_thread_with_blocked_signals_reacts_to_sigint() {
        // this test program again, but only the function below
        let mut command = Command::new(env::current_exe().unwrap());
        command
            .args(["--exact", "signals::tests::unblocks_and_waits"])
            .env(CHILD_VAR, "1");
        let child = spawn_with_blocked_signals(command);
        let status = interrupt(child, Duration::from_secs(20)).expect("ignored SIGINT");
        assert_eq!(status.signal(), Some(libc::SIGINT));
    }

    /// Otherwise the test above would prove nothing.
    #[test]
    fn blocked_signals_are_inherited() {
        let mut command = Command::new("/bin/sleep");
        command.arg("60");
        let child = spawn_with_blocked_signals(command);
        assert_eq!(interrupt(child, Duration::from_millis(500)), None);
    }

    /// Does nothing unless started by the test above.
    #[test]
    fn unblocks_and_waits() {
        if env::var_os(CHILD_VAR).is_some() {
            unblock_all().unwrap();
            thread::sleep(Duration::from_secs(60));
        }
    }
}
