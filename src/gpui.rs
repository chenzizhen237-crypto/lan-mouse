//! Runs the GPUI frontend and the daemon it needs.

use std::{io, path::PathBuf, process::Child};
#[cfg(unix)]
use std::{
    thread,
    time::{Duration, Instant},
};

use lan_mouse::config;
use lan_mouse_gpui::{Daemon, DaemonExit, DaemonStatus, Options};

/// Longer than the daemon needs to release everything, and than its supervisor
/// waits before it kills it.
#[cfg(unix)]
const STOP_TIMEOUT: Duration = Duration::from_secs(7);

pub(crate) fn run() {
    lan_mouse_gpui::run(Options {
        version: env!("CARGO_PKG_VERSION").to_owned(),
        local_commit: config::local_commit(),
        log_dir: log_dir(),
        daemon: Box::new(ChildDaemon(None)),
    });
}

/// Log files are only written on Windows, see `config::log_name`.
fn log_dir() -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local).join("lan-mouse").join("logs"))
}

/// The daemon, if it was started here.
struct ChildDaemon(Option<Child>);

impl Daemon for ChildDaemon {
    fn start(&mut self) -> io::Result<()> {
        if lan_mouse_ipc::is_service_running() {
            log::info!("daemon already running, connecting to existing instance");
            return Ok(());
        }
        // it may still exist without responding
        self.stop();
        self.0 = Some(crate::start_service()?);
        Ok(())
    }

    fn status(&mut self) -> DaemonStatus {
        let Some(child) = &mut self.0 else {
            return DaemonStatus::None;
        };
        match child.try_wait() {
            Ok(None) => DaemonStatus::Running,
            Ok(Some(status)) => {
                log::warn!("the daemon exited: {status}");
                self.0 = None;
                DaemonStatus::Exited(why(status.code()))
            }
            Err(e) => {
                log::warn!("could not get the status of the daemon: {e}");
                DaemonStatus::Running
            }
        }
    }

    fn stop(&mut self) {
        let Some(mut child) = self.0.take() else {
            return;
        };
        // on unix we give the service a chance to terminate gracefully
        #[cfg(unix)]
        {
            // SAFETY: the child was not waited for, so the pid is still its own
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
            let deadline = Instant::now() + STOP_TIMEOUT;
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
        }
        // fails if it has exited already
        let _ = child.kill();
        if let Err(e) = child.wait() {
            log::warn!("could not stop the daemon: {e}");
        }
    }
}

fn why(code: Option<i32>) -> DaemonExit {
    #[cfg(target_os = "macos")]
    if code == Some(lan_mouse::watchdog::EXIT_REPEATED_FREEZES) {
        return DaemonExit::Frozen;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = code;
    DaemonExit::Other
}
