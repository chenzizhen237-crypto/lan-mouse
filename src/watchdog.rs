//! Gives the user their input back if the whole daemon freezes on macOS.
//!
//! The lease in `input-capture` releases a capture whenever some part of the
//! daemon hangs, but nothing inside of it helps if the entire process stops.
//! The window server then takes away the event tap after about a second, but the
//! cursor stays hidden. So `lan-mouse daemon` starts the actual daemon as its
//! child and only watches it:
//!
//! ```text
//! GUI (if any) --> lan-mouse daemon (supervisor) --> lan-mouse daemon (child)
//!                        ^                               |
//!                        +------- shared memory ---------+
//! ```
//!
//! If the child stops beating while it captures input, it is killed, which makes
//! the window server drop its event tap and its cursor state, and started again.
//!
//! - The shared memory can be read while the child is frozen, so a capture which
//!   started just before is known. Neither side ever waits for the other.
//! - Only the supervisor starts and reaps the child, so the pid it kills cannot
//!   belong to another process.
//! - The child is the same executable, started the same way as before. Therefore
//!   macOS attributes it to the same app, whose permissions it keeps.
//! - The child exits when the supervisor is gone, and the supervisor when the GUI
//!   which started it is gone.
//!
//! Setting the environment variable [`DISABLE_VAR`] runs the daemon without a
//! supervisor, e.g. to stop it in a debugger.

mod policy;

use std::{
    env, fs, io,
    os::{
        fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
        unix::process::ExitStatusExt,
    },
    process::{self, Child, Command},
    ptr,
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::SeqCst},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use policy::{BEAT_INTERVAL, Daemon, Status, Step, Supervisor, Time};

/// runs the daemon without a supervisor
pub const DISABLE_VAR: &str = "LAN_MOUSE_NO_WATCHDOG";
/// Exit code of the supervisor if the daemon froze repeatedly and is not started
/// again. Differs from all codes the daemon exits with, which are passed on: 0, 1,
/// 2 (arguments), 101 (panic) and those above 128 (signals).
pub const EXIT_REPEATED_FREEZES: i32 = 75;
/// `<pid of the supervisor>:<file descriptor of the shared memory>`
const CHILD_VAR: &str = "LAN_MOUSE_SUPERVISED";

/// written by the child, read by the supervisor
#[repr(C)]
#[derive(Default)]
struct Shared {
    beats: AtomicU64,
    captures: AtomicU32,
}

impl Shared {
    /// file backing the shared memory, without a name
    fn create_file() -> io::Result<OwnedFd> {
        let path = env::temp_dir().join(format!("lan-mouse-watchdog-{}", process::id()));
        // left behind by a process which had the same pid
        let _ = fs::remove_file(&path);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        fs::remove_file(&path)?;
        file.set_len(size_of::<Shared>() as u64)?;
        Ok(file.into())
    }

    /// The mapping is never removed.
    fn map(fd: &OwnedFd) -> io::Result<&'static Shared> {
        // SAFETY: a new mapping, page aligned and as large as the file. All bit
        // patterns are valid, and only atomics access it.
        unsafe {
            let address = libc::mmap(
                ptr::null_mut(),
                size_of::<Shared>(),
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            );
            if address == libc::MAP_FAILED {
                return Err(io::Error::last_os_error());
            }
            Ok(&*address.cast::<Shared>())
        }
    }
}

/// Whether this process has to call [`supervise`] instead of running the daemon.
/// If it has been started by a supervisor, it reports to it from now on.
pub fn is_supervisor() -> bool {
    if env::var_os(DISABLE_VAR).is_some() {
        log::warn!("{DISABLE_VAR} is set: input stays captured if the daemon freezes");
        return false;
    }
    let Some((supervisor, fd)) = env::var(CHILD_VAR).ok().and_then(|v| parse_child_var(&v)) else {
        return true;
    };
    match parent_pid() {
        parent if parent == supervisor => {}
        1 => {
            log::error!("the supervisor is gone");
            process::exit(1);
        }
        // the variable was inherited through some other process, like a hook
        _ => return true,
    }
    // SAFETY: opened by the supervisor for us alone. Closed below, so that it is
    // not passed on.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    match Shared::map(&fd) {
        Ok(shared) => {
            input_capture::report_captures_to(&shared.captures);
            thread::spawn(move || beat(shared, supervisor));
        }
        Err(e) => log::error!("running without supervision: {e}"),
    }
    false
}

fn parse_child_var(value: &str) -> Option<(libc::pid_t, RawFd)> {
    let (pid, fd) = value.split_once(':')?;
    Some((pid.parse().ok()?, fd.parse().ok()?))
}

fn parent_pid() -> libc::pid_t {
    // SAFETY: always succeeds
    unsafe { libc::getppid() }
}

/// Runs in its own thread, which depends on nothing else in the daemon: it is
/// not supposed to stop unless the entire process does.
fn beat(shared: &'static Shared, supervisor: libc::pid_t) {
    run_with_high_priority();
    while parent_pid() == supervisor {
        shared.beats.fetch_add(1, SeqCst);
        thread::sleep(BEAT_INTERVAL);
    }
    log::error!("the supervisor is gone: exiting");
    // SAFETY: signals ourselves, handled like CTRL+C
    unsafe { libc::kill(libc::getpid(), libc::SIGINT) };
    thread::sleep(Duration::from_secs(5));
    process::exit(1);
}

/// Load on the machine should delay neither side.
fn run_with_high_priority() {
    const QOS_CLASS_USER_INTERACTIVE: libc::c_uint = 0x21;
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(
            qos_class: libc::c_uint,
            relative_priority: libc::c_int,
        ) -> libc::c_int;
    }
    // SAFETY: only affects the current thread
    unsafe { pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0) };
}

/// signal asking us to exit
static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_stop_signal(_: libc::c_int) {
    STOP.store(true, SeqCst);
}

/// Run the daemon as a child process and return its exit code. If it was
/// `started_by_gui`, it is stopped when that exits.
pub fn supervise(started_by_gui: bool) -> io::Result<i32> {
    let gui = parent_pid();
    let handler = on_stop_signal as extern "C" fn(libc::c_int);
    for signal in [libc::SIGINT, libc::SIGTERM] {
        // SAFETY: the handler only stores to an atomic
        unsafe { libc::signal(signal, handler as libc::sighandler_t) };
    }
    run_with_high_priority();

    let file = Shared::create_file()?;
    let shared = Shared::map(&file)?;
    // unlike the original, a duplicate is inherited by the child
    // SAFETY: valid file descriptor
    let inherited = match unsafe { libc::dup(file.as_raw_fd()) } {
        -1 => return Err(io::Error::last_os_error()),
        // SAFETY: just created
        fd => unsafe { OwnedFd::from_raw_fd(fd) },
    };
    let child_var = format!("{}:{}", process::id(), inherited.as_raw_fd());
    let mut daemon = DaemonProcess::new(shared, move || {
        let mut command = Command::new(env::current_exe()?);
        command
            .args(env::args_os().skip(1))
            .env(CHILD_VAR, &child_var);
        Ok(command)
    });
    run(&mut daemon, || {
        let gui_gone = started_by_gui && (gui == 1 || parent_pid() != gui);
        STOP.load(SeqCst) || gui_gone
    })
}

fn run(daemon: &mut impl Daemon, mut stop: impl FnMut() -> bool) -> io::Result<i32> {
    let start = Instant::now();
    let mut supervisor = Supervisor::new();
    loop {
        let now = Time {
            monotonic: start.elapsed(),
            wall: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default(),
        };
        match supervisor.step(daemon, stop(), now)? {
            Step::Continue(delay) => thread::sleep(delay),
            Step::Exit(code) => return Ok(code),
        }
    }
}

struct DaemonProcess<F> {
    command: F,
    shared: &'static Shared,
    child: Option<Child>,
}

impl<F: FnMut() -> io::Result<Command>> DaemonProcess<F> {
    fn new(shared: &'static Shared, command: F) -> Self {
        Self {
            command,
            shared,
            child: None,
        }
    }
}

impl<F: FnMut() -> io::Result<Command>> Daemon for DaemonProcess<F> {
    fn start(&mut self) -> io::Result<()> {
        // the previous one has exited, but may have done so during a capture
        self.shared.beats.store(0, SeqCst);
        self.shared.captures.store(0, SeqCst);
        self.child = Some((self.command)()?.spawn()?);
        Ok(())
    }

    fn status(&self) -> Status {
        Status {
            beats: self.shared.beats.load(SeqCst),
            capturing: self.shared.captures.load(SeqCst) != 0,
        }
    }

    fn interrupt(&mut self) {
        if let Some(child) = &self.child {
            // SAFETY: `exited` forgets the child when it is reaped, until then
            // its pid is not used again
            unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) };
        }
    }

    fn kill(&mut self) -> io::Result<()> {
        self.child.as_mut().map_or(Ok(()), Child::kill)
    }

    fn exited(&mut self) -> io::Result<Option<i32>> {
        let Some(child) = &mut self.child else {
            return Ok(Some(0));
        };
        let Some(status) = child.try_wait()? else {
            return Ok(None);
        };
        self.child = None;
        // like a shell reports it
        let signal = status.signal().unwrap_or_default();
        Ok(Some(status.code().unwrap_or(128 + signal)))
    }
}

/// Whatever happens to the supervisor, short of being killed, the daemon does
/// not outlive it.
impl<F> Drop for DaemonProcess<F> {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn pid_exists(pid: u32) -> bool {
        // SAFETY: signal 0 only checks
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    /// With a harmless process instead of the daemon.
    #[test]
    fn stopped_process_is_killed_and_started_again() {
        // may be ignored if the tests run in the background, and is inherited
        // SAFETY: restores the default
        unsafe { libc::signal(libc::SIGINT, libc::SIG_DFL) };
        let shared: &'static Shared = Box::leak(Box::default());
        let starts = RefCell::new(vec![]);
        let mut daemon = DaemonProcess::new(shared, || {
            starts.borrow_mut().push(Instant::now());
            let mut command = Command::new("/bin/sleep");
            command.arg("60");
            Ok(command)
        });
        let mut captured_at = None;
        let code = run(&mut daemon, || match starts.borrow().len() {
            1 => {
                // captures and does not beat, like a stopped daemon
                captured_at.get_or_insert_with(Instant::now);
                shared.captures.store(1, SeqCst);
                false
            }
            // the new one is running: stop
            n => n > 1,
        })
        .unwrap();

        assert_eq!(code, 128 + libc::SIGINT);
        assert_eq!(starts.borrow().len(), 2);
        // the first observation counts as a gap in our own clock
        let restarted_after = starts.borrow()[1] - captured_at.unwrap();
        assert!(restarted_after < Duration::from_secs(4));
        assert_eq!(shared.captures.load(SeqCst), 0);
    }

    #[test]
    fn child_does_not_outlive_its_supervisor() {
        let shared: &'static Shared = Box::leak(Box::default());
        let mut daemon = DaemonProcess::new(shared, || {
            let mut command = Command::new("/bin/sleep");
            command.arg("60");
            Ok(command)
        });
        daemon.start().unwrap();
        let pid = daemon.child.as_ref().unwrap().id();
        assert!(pid_exists(pid));
        drop(daemon);
        assert!(!pid_exists(pid));
    }

    #[test]
    fn shared_memory_is_seen_through_every_mapping() {
        let file = Shared::create_file().unwrap();
        let (a, b) = (Shared::map(&file).unwrap(), Shared::map(&file).unwrap());
        assert!(!ptr::eq(a, b));
        a.beats.store(7, SeqCst);
        a.captures.store(1, SeqCst);
        assert_eq!(b.beats.load(SeqCst), 7);
        assert_eq!(b.captures.load(SeqCst), 1);
    }

    #[test]
    fn child_variable() {
        assert_eq!(parse_child_var("123:4"), Some((123, 4)));
        assert_eq!(parse_child_var("123"), None);
        assert_eq!(parse_child_var("a:b"), None);
    }
}
