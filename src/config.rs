use crate::capture_test::TestCaptureArgs;
use crate::emulation_test::TestEmulationArgs;
use clap::{Parser, Subcommand, ValueEnum};
use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, Watcher};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::env::{self, VarError};
use std::fmt::Display;
use std::fs::{self, File};
use std::io::Write;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc,
};
use std::thread::{self, JoinHandle};
use std::{collections::HashSet, io};
use thiserror::Error;
use toml;
use toml_edit::{self, DocumentMut};

use lan_mouse_cli::CliArgs;
use lan_mouse_ipc::{
    DEFAULT_PORT, Position,
    layout::{Point, Rect, valid_displays, valid_point, valid_size},
};

use input_event::scancode::{
    self,
    Linux::{KeyLeftAlt, KeyLeftCtrl, KeyLeftMeta, KeyLeftShift},
};

use shadow_rs::shadow;

shadow!(build);

/// Local build's 8-byte ASCII short commit hash, suitable for use
/// in [`lan_mouse_proto::ProtoEvent::Hello`]. Pads with `'?'` if
/// shadow_rs returns an unexpected length so the field is always
/// well-formed on the wire.
pub fn local_commit() -> [u8; 8] {
    let bytes = build::SHORT_COMMIT.as_bytes();
    let mut out = [b'?'; 8];
    let n = bytes.len().min(8);
    out[..n].copy_from_slice(&bytes[..n]);
    out
}

const CONFIG_FILE_NAME: &str = "config.toml";
const CERT_FILE_NAME: &str = "lan-mouse.pem";

pub(crate) fn default_path() -> Result<PathBuf, VarError> {
    #[cfg(unix)]
    let default_path = {
        let xdg_config_home =
            env::var("XDG_CONFIG_HOME").unwrap_or(format!("{}/.config", env::var("HOME")?));
        format!("{xdg_config_home}/lan-mouse/")
    };

    #[cfg(not(unix))]
    let default_path = {
        let app_data =
            env::var("LOCALAPPDATA").unwrap_or(format!("{}/.config", env::var("USERPROFILE")?));
        format!("{app_data}\\lan-mouse\\")
    };
    Ok(PathBuf::from(default_path))
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
struct ConfigToml {
    capture_backend: Option<CaptureBackend>,
    emulation_backend: Option<EmulationBackend>,
    port: Option<u16>,
    release_bind: Option<Vec<scancode::Linux>>,
    cert_path: Option<PathBuf>,
    clients: Option<Vec<TomlClient>>,
    authorized_fingerprints: Option<HashMap<String, String>>,
}

#[derive(Clone, Serialize, Deserialize, Debug, Eq, PartialEq)]
struct TomlClient {
    hostname: Option<String>,
    host_name: Option<String>,
    ips: Option<Vec<IpAddr>>,
    port: Option<u16>,
    position: Option<Position>,
    activate_on_startup: Option<bool>,
    enter_hook: Option<String>,
    leave_hook: Option<String>,
    /// see [`lan_mouse_ipc::ClientConfig::place`]; versions which do not know it use
    /// `position`
    place: Option<Point>,
    /// The displays of the client when it was last connected
    displays: Option<Vec<Rect>>,
    /// width and height, see [`lan_mouse_ipc::ClientState::room`]
    room: Option<(i32, i32)>,
}

impl ConfigToml {
    fn new(path: &Path) -> Result<ConfigToml, ConfigError> {
        let config = fs::read_to_string(path)?;
        Ok(toml::from_str::<_>(&config)?)
    }
}

#[derive(Parser, Debug)]
#[command(author, version=build::CLAP_LONG_VERSION, about, long_about = None)]
struct Args {
    /// the listen port for lan-mouse
    #[arg(short, long)]
    port: Option<u16>,

    /// wait for a window to overlay the capture / emulation dialogs
    /// used internally
    #[arg(long, hide = true)]
    pub(crate) wait_for_window: bool,

    /// non-default config file location
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// capture backend override
    #[arg(long)]
    capture_backend: Option<CaptureBackend>,

    /// emulation backend override
    #[arg(long)]
    emulation_backend: Option<EmulationBackend>,

    /// path to non-default certificate location
    #[arg(long)]
    cert_path: Option<PathBuf>,

    /// subcommands
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand, Clone, Debug, Eq, PartialEq)]
pub enum Command {
    /// test input emulation
    TestEmulation(TestEmulationArgs),
    /// test input capture
    TestCapture(TestCaptureArgs),
    /// Lan Mouse commandline interface
    Cli(CliArgs),
    /// run in daemon mode
    Daemon,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
pub enum CaptureBackend {
    #[cfg(libei_capture)]
    #[serde(rename = "input-capture-portal")]
    InputCapturePortal,
    #[cfg(layer_shell_capture)]
    #[serde(rename = "layer-shell")]
    LayerShell,
    #[cfg(x11_capture)]
    #[serde(rename = "x11")]
    X11,
    #[cfg(windows)]
    #[serde(rename = "windows")]
    Windows,
    #[cfg(target_os = "macos")]
    #[serde(rename = "macos")]
    MacOs,
    #[serde(rename = "dummy")]
    Dummy,
}

impl Display for CaptureBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(libei_capture)]
            CaptureBackend::InputCapturePortal => write!(f, "input-capture-portal"),
            #[cfg(layer_shell_capture)]
            CaptureBackend::LayerShell => write!(f, "layer-shell"),
            #[cfg(x11_capture)]
            CaptureBackend::X11 => write!(f, "X11"),
            #[cfg(windows)]
            CaptureBackend::Windows => write!(f, "windows"),
            #[cfg(target_os = "macos")]
            CaptureBackend::MacOs => write!(f, "MacOS"),
            CaptureBackend::Dummy => write!(f, "dummy"),
        }
    }
}

impl From<CaptureBackend> for input_capture::Backend {
    fn from(backend: CaptureBackend) -> Self {
        match backend {
            #[cfg(libei_capture)]
            CaptureBackend::InputCapturePortal => Self::InputCapturePortal,
            #[cfg(layer_shell_capture)]
            CaptureBackend::LayerShell => Self::LayerShell,
            #[cfg(x11_capture)]
            CaptureBackend::X11 => Self::X11,
            #[cfg(windows)]
            CaptureBackend::Windows => Self::Windows,
            #[cfg(target_os = "macos")]
            CaptureBackend::MacOs => Self::MacOs,
            CaptureBackend::Dummy => Self::Dummy,
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize, ValueEnum)]
pub enum EmulationBackend {
    #[cfg(wlroots_emulation)]
    #[serde(rename = "wlroots")]
    Wlroots,
    #[cfg(libei_emulation)]
    #[serde(rename = "libei")]
    Libei,
    #[cfg(rdp_emulation)]
    #[serde(rename = "xdp")]
    Xdp,
    #[cfg(x11_emulation)]
    #[serde(rename = "x11")]
    X11,
    #[cfg(windows)]
    #[serde(rename = "windows")]
    Windows,
    #[cfg(target_os = "macos")]
    #[serde(rename = "macos")]
    MacOs,
    #[serde(rename = "dummy")]
    Dummy,
}

impl From<EmulationBackend> for input_emulation::Backend {
    fn from(backend: EmulationBackend) -> Self {
        match backend {
            #[cfg(wlroots_emulation)]
            EmulationBackend::Wlroots => Self::Wlroots,
            #[cfg(libei_emulation)]
            EmulationBackend::Libei => Self::Libei,
            #[cfg(rdp_emulation)]
            EmulationBackend::Xdp => Self::Xdp,
            #[cfg(x11_emulation)]
            EmulationBackend::X11 => Self::X11,
            #[cfg(windows)]
            EmulationBackend::Windows => Self::Windows,
            #[cfg(target_os = "macos")]
            EmulationBackend::MacOs => Self::MacOs,
            EmulationBackend::Dummy => Self::Dummy,
        }
    }
}

impl Display for EmulationBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            #[cfg(wlroots_emulation)]
            EmulationBackend::Wlroots => write!(f, "wlroots"),
            #[cfg(libei_emulation)]
            EmulationBackend::Libei => write!(f, "libei"),
            #[cfg(rdp_emulation)]
            EmulationBackend::Xdp => write!(f, "xdg-desktop-portal"),
            #[cfg(x11_emulation)]
            EmulationBackend::X11 => write!(f, "X11"),
            #[cfg(windows)]
            EmulationBackend::Windows => write!(f, "windows"),
            #[cfg(target_os = "macos")]
            EmulationBackend::MacOs => write!(f, "macos"),
            EmulationBackend::Dummy => write!(f, "dummy"),
        }
    }
}

#[derive(Debug)]
pub struct Config {
    /// command line arguments
    args: Args,
    /// path to the certificate file used
    cert_path: PathBuf,
    /// path to the config file used
    config_path: PathBuf,
    /// path to config directory (parent of above)
    config_dir: PathBuf,
    /// the (optional) toml config and it's path
    config_toml: Option<ConfigToml>,
    /// filesystem watcher
    watcher: notify::RecommendedWatcher,
    /// says that the config file may have changed
    watch_rx: tokio::sync::mpsc::Receiver<()>,
    writer: Option<Writer>,
}

/// Writes the config on a thread of its own, because that may take a while and input
/// must not wait for it. Dropping it waits until everything is written.
#[derive(Debug)]
struct Writer {
    tx: Option<mpsc::Sender<String>>,
    /// how many are not written yet
    pending: Arc<AtomicUsize>,
    thread: Option<JoinHandle<()>>,
}

impl Writer {
    fn new(path: PathBuf) -> Self {
        let (tx, rx) = mpsc::channel::<String>();
        let pending = Arc::new(AtomicUsize::new(0));
        let left = pending.clone();
        let thread = thread::spawn(move || {
            while let Ok(mut content) = rx.recv() {
                let mut count = 1;
                // only the last one matters
                for newer in rx.try_iter() {
                    content = newer;
                    count += 1;
                }
                if let Err(e) = replace(&path, &content) {
                    log::warn!("failed to write config: {e}");
                }
                left.fetch_sub(count, Ordering::SeqCst);
            }
        });
        Self {
            tx: Some(tx),
            pending,
            thread: Some(thread),
        }
    }

    fn write(&self, content: String) {
        self.pending.fetch_add(1, Ordering::SeqCst);
        // the thread only ends when this is dropped
        let _ = self.tx.as_ref().map(|tx| tx.send(content));
    }

    fn is_busy(&self) -> bool {
        self.pending.load(Ordering::SeqCst) > 0
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.tx.take();
        if self.thread.take().is_some_and(|t| t.join().is_err()) {
            log::error!("failed to write config: the thread panicked");
        }
    }
}

/// Keeps a config which cannot be loaded, because of a typo for instance, before it is
/// replaced. Older backups stay.
fn back_up_unreadable(path: &Path) -> io::Result<()> {
    match ConfigToml::new(path) {
        Ok(_) => return Ok(()),
        Err(ConfigError::Io(e)) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(_) => {}
    }
    let content = fs::read(path)?;
    let permissions = fs::metadata(path)?.permissions();
    let mut n = 1;
    loop {
        let mut backup = path.as_os_str().to_owned();
        backup.push(format!(".bak{n}"));
        match File::options().write(true).create_new(true).open(&backup) {
            Ok(mut file) => {
                let written = file
                    .set_permissions(permissions)
                    .and_then(|()| file.write_all(&content))
                    .and_then(|()| file.sync_all());
                match written {
                    Ok(()) => log::warn!("the config could not be read, it is now {backup:?}"),
                    Err(_) => drop(fs::remove_file(&backup)),
                }
                return written;
            }
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            Err(_) if fs::read(&backup).is_ok_and(|old| old == content) => return Ok(()),
            Err(_) => n += 1,
        }
    }
}

/// Replaces the file at once, so that a crash leaves either the old or the new one.
fn replace(path: &Path, content: &str) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    // a link stays one
    let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut new = path.clone().into_os_string();
    new.push(".new");
    let written = (|| {
        let mut file = File::create(&new)?;
        if let Ok(old) = fs::metadata(&path) {
            file.set_permissions(old.permissions())?;
        }
        file.write_all(content.as_bytes())?;
        file.sync_all()?;
        drop(file);
        back_up_unreadable(&path)?;
        fs::rename(&new, &path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&new);
    }
    written
}

/// Whether the file at `path` may have another content after this. Many editors replace
/// it by renaming another one, and Windows does not tell what was modified.
fn may_change(event: &Event, path: &Path) -> bool {
    let kind = matches!(
        event.kind,
        EventKind::Create(_)
            | EventKind::Modify(ModifyKind::Any | ModifyKind::Data(_) | ModifyKind::Name(_))
            | EventKind::Remove(_)
    );
    event.need_rescan() || kind && event.paths.iter().any(|p| p == path)
}

pub struct ConfigClient {
    pub ips: HashSet<IpAddr>,
    pub hostname: Option<String>,
    pub port: u16,
    pub pos: Position,
    pub active: bool,
    pub enter_hook: Option<String>,
    pub leave_hook: Option<String>,
    pub place: Option<Point>,
    /// empty if they are not known
    pub displays: Vec<Rect>,
    pub room: Option<(i32, i32)>,
}

impl From<TomlClient> for ConfigClient {
    fn from(toml: TomlClient) -> Self {
        let active = toml.activate_on_startup.unwrap_or(false);
        let enter_hook = toml.enter_hook;
        let leave_hook = toml.leave_hook;
        let hostname = toml.hostname;
        let ips = HashSet::from_iter(toml.ips.into_iter().flatten());
        let port = toml.port.unwrap_or(DEFAULT_PORT);
        let pos = toml.position.unwrap_or_default();
        Self {
            ips,
            hostname,
            port,
            pos,
            active,
            enter_hook,
            leave_hook,
            place: toml.place.filter(|&place| valid_point(place)),
            displays: toml
                .displays
                .filter(|displays| valid_displays(displays))
                .unwrap_or_default(),
            room: toml.room.filter(|&room| valid_size(room)),
        }
    }
}

impl From<ConfigClient> for TomlClient {
    fn from(client: ConfigClient) -> Self {
        let hostname = client.hostname;
        let host_name = None;
        let mut ips = client.ips.into_iter().collect::<Vec<_>>();
        ips.sort();
        let ips = Some(ips);
        let port = if client.port == DEFAULT_PORT {
            None
        } else {
            Some(client.port)
        };
        let position = Some(client.pos);
        let activate_on_startup = if client.active { Some(true) } else { None };
        let enter_hook = client.enter_hook;
        let leave_hook = client.leave_hook;
        Self {
            hostname,
            host_name,
            ips,
            port,
            position,
            activate_on_startup,
            enter_hook,
            leave_hook,
            place: client.place,
            displays: Some(client.displays).filter(|displays| !displays.is_empty()),
            room: client.room,
        }
    }
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error(transparent)]
    Toml(#[from] toml::de::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Var(#[from] VarError),
    #[error(transparent)]
    Watcher(#[from] notify::Error),
}

const DEFAULT_RELEASE_KEYS: [scancode::Linux; 4] =
    [KeyLeftCtrl, KeyLeftShift, KeyLeftMeta, KeyLeftAlt];

/// Name of the log file for the command we were started with, `None` for
/// commands that do not keep running.
#[cfg(windows)]
pub(crate) fn log_name() -> Option<&'static str> {
    match Args::try_parse().ok()?.command {
        None => Some("gui"),
        Some(Command::Daemon) => Some("daemon"),
        Some(_) => None,
    }
}

impl Config {
    pub fn new() -> Result<Self, ConfigError> {
        Self::with_args(Args::parse())
    }

    fn with_args(args: Args) -> Result<Self, ConfigError> {
        // --config <file> overrules default location
        let config_path = args
            .config
            .clone()
            .unwrap_or(default_path()?.join(CONFIG_FILE_NAME));
        let config_dir = config_path
            .parent()
            .expect("config directory")
            .to_path_buf();

        // Ensure the config directory exists and write a default config file
        // if none is present. Runs on every Config::new(), regardless of which
        // entry path (GUI main, spawned daemon, CLI, test commands) we're on,
        // so a fresh Mac never hits "No such file or directory" on config.toml
        // and notify::Watcher (which requires the dir to exist on macOS
        // FSEvents and some Linux backends) has a concrete path to watch.
        fs::create_dir_all(&config_dir)?;
        if !config_path.exists() {
            let default_toml = toml::to_string_pretty(&ConfigToml::default())
                .expect("default ConfigToml serialization cannot fail");
            fs::write(&config_path, default_toml)?;
        }

        let config_toml = match ConfigToml::new(&config_path) {
            Err(e) => {
                log::warn!("{config_path:?}: {e}");
                log::warn!("Continuing without config file ...");
                None
            }
            Ok(c) => Some(c),
        };

        // --cert-path <file> overrules default location
        let cert_path = args
            .cert_path
            .clone()
            .or(config_toml.as_ref().and_then(|c| c.cert_path.clone()))
            .unwrap_or(default_path()?.join(CERT_FILE_NAME));

        // One is enough, because the file is read after it was taken out. This must never
        // block: most commands do not listen, and the watcher could not be stopped then.
        let (tx, watch_rx) = tokio::sync::mpsc::channel(1);
        let path = config_path.clone();
        let watcher = RecommendedWatcher::new(
            move |event| match event {
                Ok(event) if may_change(&event, &path) => {
                    let _ = tx.try_send(());
                }
                Ok(_) => {}
                Err(e) => log::warn!("failed to watch the config: {e}"),
            },
            notify::Config::default(),
        )?;
        let mut config = Config {
            args,
            cert_path,
            config_path,
            config_dir,
            config_toml,
            watcher,
            watch_rx,
            writer: None,
        };
        config.watch()?;
        Ok(config)
    }

    fn watch(&mut self) -> Result<(), notify::Error> {
        self.watcher
            .watch(&self.config_dir, notify::RecursiveMode::NonRecursive)?;
        Ok(())
    }

    /// Waits until somebody else has changed the config file, and loads it.
    pub async fn changed(&mut self) {
        loop {
            self.watch_rx.recv().await.expect("channel closed");
            // it is about to be replaced by what we already know
            if self.writer.as_ref().is_some_and(Writer::is_busy) {
                continue;
            }
            match self.read_from_disk() {
                Ok(true) => return,
                Ok(false) => {}
                // it may be missing for a moment while an editor replaces it
                Err(e) => log::warn!("{:?}: {e}", self.config_path),
            }
        }
    }

    /// the command to run
    pub fn command(&self) -> Option<Command> {
        self.args.command.clone()
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    /// public key fingerprints authorized for connection
    pub fn authorized_fingerprints(&self) -> HashMap<String, String> {
        self.config_toml
            .as_ref()
            .and_then(|c| c.authorized_fingerprints.clone())
            .unwrap_or_default()
    }

    /// path to certificate
    pub fn cert_path(&self) -> &Path {
        &self.cert_path
    }

    /// optional input-capture backend override
    pub fn capture_backend(&self) -> Option<CaptureBackend> {
        self.args
            .capture_backend
            .or(self.config_toml.as_ref().and_then(|c| c.capture_backend))
    }

    /// optional input-emulation backend override
    pub fn emulation_backend(&self) -> Option<EmulationBackend> {
        self.args
            .emulation_backend
            .or(self.config_toml.as_ref().and_then(|c| c.emulation_backend))
    }

    /// the port to use (initially)
    pub fn port(&self) -> u16 {
        self.args
            .port
            .or(self.config_toml.as_ref().and_then(|c| c.port))
            .unwrap_or(DEFAULT_PORT)
    }

    pub fn wait_for_window(&self) -> bool {
        self.args.wait_for_window
    }

    /// list of configured clients
    pub fn clients(&self) -> Vec<ConfigClient> {
        self.config_toml
            .as_ref()
            .map(|c| c.clients.clone())
            .unwrap_or_default()
            .into_iter()
            .flatten()
            .map(From::<TomlClient>::from)
            .collect()
    }

    /// release bind for returning control to the host
    pub fn release_bind(&self) -> Vec<scancode::Linux> {
        self.config_toml
            .as_ref()
            .and_then(|c| c.release_bind.clone())
            .unwrap_or(Vec::from_iter(DEFAULT_RELEASE_KEYS.iter().cloned()))
    }

    /// Set the configured clients. An empty list is ignored, as it may only mean
    /// that the clients are not known, see [`Self::clear_clients`].
    pub fn set_clients(&mut self, clients: Vec<ConfigClient>) {
        if clients.is_empty() {
            return;
        }
        if self.config_toml.is_none() {
            self.config_toml = Some(Default::default());
        }
        self.config_toml.as_mut().expect("config").clients =
            Some(clients.into_iter().map(|c| c.into()).collect::<Vec<_>>());
    }

    /// Forget all clients, because the user removed the last one.
    pub fn clear_clients(&mut self) {
        self.config_toml
            .get_or_insert_with(Default::default)
            .clients = Some(vec![]);
    }

    /// set authorized keys
    pub fn set_authorized_keys(&mut self, fingerprints: HashMap<String, String>) {
        if self.config_toml.is_none() {
            self.config_toml = Some(Default::default());
        }
        self.config_toml
            .as_mut()
            .expect("config")
            .authorized_fingerprints = Some(fingerprints);
    }

    /// set the listen port
    pub fn set_port(&mut self, port: u16) {
        if self.config_toml.is_none() {
            self.config_toml = Some(Default::default());
        }
        self.config_toml.as_mut().expect("config").port = Some(port);
    }

    /// set the keys that release the capture
    pub fn set_release_bind(&mut self, release_bind: Vec<scancode::Linux>) {
        self.config_toml
            .get_or_insert_with(Default::default)
            .release_bind = Some(release_bind);
    }

    pub fn read_from_disk(&mut self) -> Result<bool, io::Error> {
        log::info!("reading config from {:?}", self.config_path);

        let current_config = fs::read_to_string(&self.config_path)?;
        let current_config = match current_config.parse::<DocumentMut>() {
            Ok(c) => c,
            Err(e) => {
                log::warn!("{:?} {e}", self.config_path());
                return Ok(false);
            }
        };
        let mut changed = false;
        match toml_edit::de::from_document::<ConfigToml>(current_config) {
            Ok(current_config) => {
                changed = self
                    .config_toml
                    .as_ref()
                    .is_none_or(|c| c != &current_config);
                self.config_toml.replace(current_config);
            }
            Err(e) => log::warn!("{:?} {e}", self.config_path()),
        };
        if changed {
            log::info!("config changed");
        } else {
            log::info!("config unchanged");
        }
        Ok(changed)
    }

    /// Save this in the background, see [`Self::flush`].
    pub fn write_back(&mut self) {
        log::info!("writing config to {:?}", self.config_path);
        /* the new config */
        let new_config = self.config_toml.clone().unwrap_or_default();
        let new_config = toml_edit::ser::to_string_pretty(&new_config).expect("config");

        /*
         * TODO merge with current config file to preserve comments
         * => eventually we might want to split this up into clients configured
         * via the config file and clients managed through the GUI / frontend.
         * The latter should be saved to $XDG_DATA_HOME instead of $XDG_CONFIG_HOME,
         * and clients configured through .config could be made permanent.
         * For now we just override the config file.
         */

        let path = &self.config_path;
        let writer = self.writer.get_or_insert_with(|| Writer::new(path.clone()));
        writer.write(new_config);
    }

    /// Wait until everything is saved.
    pub fn flush(&mut self) {
        self.writer = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn frontends_know_the_default_release_bind() {
        assert_eq!(
            DEFAULT_RELEASE_KEYS.map(|key| key as u32),
            lan_mouse_ipc::DEFAULT_RELEASE_BIND
        );
    }

    /// with a config file that is removed afterwards
    fn with_config(name: &str, content: &str, test: impl FnOnce(&dyn Fn() -> Config)) {
        let dir = env::temp_dir().join(format!("lan-mouse-test-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(CONFIG_FILE_NAME);
        fs::write(&path, content).unwrap();
        test(&|| {
            let args = ["lan-mouse".as_ref(), "--config".as_ref(), path.as_os_str()];
            Config::with_args(Args::parse_from(args)).unwrap()
        });
        fs::remove_dir_all(&dir).unwrap();
    }

    const ONE_CLIENT: &str = "[[clients]]\nhostname = \"studio\"\nposition = \"right\"\n";

    #[test]
    fn removing_the_last_client_is_saved() {
        with_config("remove-last", ONE_CLIENT, |open| {
            let mut config = open();
            assert_eq!(config.clients().len(), 1);
            config.clear_clients();
            // the service sets all clients before it saves
            config.set_clients(vec![]);
            config.write_back();
            config.flush();
            assert!(open().clients().is_empty());
        });
    }

    #[test]
    fn an_empty_list_alone_does_not_remove_clients() {
        with_config("keep", ONE_CLIENT, |open| {
            let mut config = open();
            config.set_clients(vec![]);
            config.write_back();
            config.flush();
            let clients = open().clients();
            assert_eq!(clients.len(), 1);
            assert_eq!(clients[0].hostname.as_deref(), Some("studio"));
        });
    }

    #[test]
    fn place_of_a_client_is_kept() {
        let place = Point { x: 1512, y: -240 };
        let displays = vec![
            Rect::new(0, 0, 2560, 1440),
            Rect::new(-1080, -200, 1080, 1920),
        ];
        with_config("place", ONE_CLIENT, |open| {
            let mut config = open();
            let mut clients = config.clients();
            // as written by an older version
            assert_eq!(clients[0].place, None);
            assert!(clients[0].displays.is_empty());
            clients[0].place = Some(place);
            clients[0].displays = displays.clone();
            clients[0].room = Some((4000, 2000));
            config.set_clients(clients);
            config.write_back();
            config.flush();
            let clients = open().clients();
            assert_eq!(clients[0].place, Some(place));
            assert_eq!(clients[0].displays, displays);
            assert_eq!(clients[0].room, Some((4000, 2000)));
            // which is no reason to load it again
            assert!(!config.read_from_disk().unwrap());
            // which is all that older versions look at
            assert_eq!(clients[0].pos, Position::Right);
            assert_eq!(clients[0].hostname.as_deref(), Some("studio"));
        });
    }

    #[test]
    fn nothing_is_added_for_a_client_without_a_place() {
        with_config("no-place", ONE_CLIENT, |open| {
            let mut config = open();
            let clients = config.clients();
            config.set_clients(clients);
            config.write_back();
            config.flush();
            let content = fs::read_to_string(config.config_path()).unwrap();
            assert!(content.contains("studio"));
            assert!(!content.contains("place") && !content.contains("displays"));
            assert!(!content.contains("room"));
        });
    }

    #[test]
    fn absurd_places_are_ignored() {
        let content = format!(
            "{ONE_CLIENT}place = {{ x = 2000000000, y = 0 }}\n\
             displays = [{{ x = 0, y = 0, width = 0, height = -1 }}]\n\
             room = [0, 40000]\n"
        );
        with_config("absurd", &content, |open| {
            let clients = open().clients();
            assert_eq!(clients.len(), 1);
            assert_eq!(clients[0].place, None);
            assert!(clients[0].displays.is_empty());
            assert_eq!(clients[0].room, None);
        });
    }

    #[test]
    fn saving_replaces_the_file_at_once() {
        with_config("replace", ONE_CLIENT, |open| {
            let mut config = open();
            let path = config.config_path().to_owned();
            // whoever has opened the old one still sees all of it
            let mut old = File::open(&path).unwrap();
            for port in 5000..5100 {
                config.set_port(port);
                config.write_back();
            }
            config.flush();
            let mut content = String::new();
            io::Read::read_to_string(&mut old, &mut content).unwrap();
            assert_eq!(content, ONE_CLIENT);
            // the last one counts, and nothing else is left
            assert_eq!(open().port(), 5099);
            let files = fs::read_dir(path.parent().unwrap()).unwrap();
            assert_eq!(files.count(), 1);
        });
    }

    /// fails instead of hanging
    fn within(time: Duration, test: impl FnOnce() + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let test = thread::spawn(move || {
            test();
            let _ = tx.send(());
        });
        match rx.recv_timeout(time) {
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("not done after {time:?}"),
            _ => test.join().unwrap(),
        }
    }

    #[test]
    fn closing_the_config_never_hangs() {
        within(Duration::from_secs(60), || {
            with_config("close", ONE_CLIENT, |open| {
                for _ in 0..200 {
                    drop(open());
                }
                // not even if nobody has listened to any changes
                let config = open();
                for i in 0..100 {
                    let port = format!("port = {}\n", 5000 + i);
                    fs::write(config.config_path(), port).unwrap();
                    thread::sleep(Duration::from_millis(5));
                }
            });
        });
    }

    /// whether a change by somebody else is noticed in time
    async fn is_changed(config: &mut Config, time: Duration) -> bool {
        tokio::time::timeout(time, config.changed()).await.is_ok()
    }

    /// loads changes until this one is there
    async fn wait_for_port(config: &mut Config, port: u16) {
        while config.port() != port {
            let changed = is_changed(config, Duration::from_secs(20)).await;
            assert!(changed, "port {port} was not loaded");
        }
    }

    #[test]
    fn config_edited_by_hand_is_loaded() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        with_config("reload", ONE_CLIENT, |open| {
            runtime.block_on(async {
                let mut config = open();
                let path = config.config_path().to_owned();
                let quiet = Duration::from_secs(2);
                let edit = |port| fs::write(&path, format!("port = {port}\n")).unwrap();
                let rename = |port| {
                    let new = path.with_file_name("edited.toml");
                    fs::write(&new, format!("port = {port}\n")).unwrap();
                    fs::rename(&new, &path).unwrap();
                };
                edit(5001);
                wait_for_port(&mut config, 5001).await;
                rename(5002);
                wait_for_port(&mut config, 5002).await;
                // what was saved here is not loaded again
                config.set_port(5003);
                config.write_back();
                assert!(!is_changed(&mut config, quiet).await);
                config.flush();
                assert!(!is_changed(&mut config, quiet).await);
                assert_eq!(config.port(), 5003);
                // and the new file is still watched
                edit(5004);
                wait_for_port(&mut config, 5004).await;
                rename(5005);
                wait_for_port(&mut config, 5005).await;
                // it is not there for a moment
                fs::remove_file(&path).unwrap();
                assert!(!is_changed(&mut config, quiet).await);
                edit(5006);
                wait_for_port(&mut config, 5006).await;
            });
        });
    }

    #[test]
    fn only_new_content_matters() {
        use notify::event::{AccessKind, DataChange, MetadataKind, RenameMode};
        let path = Path::new("/config/config.toml");
        let may_change = |kind, name: &str| {
            let event = Event::new(kind).add_path(path.with_file_name(name));
            may_change(&event, path)
        };
        for kind in [
            EventKind::Modify(ModifyKind::Any),
            EventKind::Modify(ModifyKind::Data(DataChange::Any)),
            EventKind::Modify(ModifyKind::Name(RenameMode::Any)),
            EventKind::Modify(ModifyKind::Name(RenameMode::To)),
        ] {
            assert!(may_change(kind, CONFIG_FILE_NAME), "{kind:?}");
            assert!(!may_change(kind, "config.toml.new"), "{kind:?}");
        }
        // reading it is no reason to read it again
        for kind in [
            EventKind::Access(AccessKind::Any),
            EventKind::Modify(ModifyKind::Metadata(MetadataKind::Any)),
        ] {
            assert!(!may_change(kind, CONFIG_FILE_NAME), "{kind:?}");
        }
    }

    #[test]
    fn unreadable_config_is_kept_when_it_is_replaced() {
        with_config("backup", ONE_CLIENT, |open| {
            let mut config = open();
            let path = config.config_path().to_owned();
            let mut save = |port| {
                config.set_port(port);
                config.write_back();
                config.flush();
                assert_eq!(open().port(), port);
            };
            let backups = || {
                let names = (1..).map(|n| path.with_file_name(format!("config.toml.bak{n}")));
                let backups = names.map_while(|name| fs::read(name).ok());
                backups.collect::<Vec<_>>()
            };
            // a typo, a wrong value, not even text
            let broken: [&[u8]; 3] = [b"port = 50 00\n", b"port = \"a\"\n", b"\xff\xfe"];
            save(5001);
            assert!(backups().is_empty());
            for (i, content) in broken.into_iter().enumerate() {
                fs::write(&path, content).unwrap();
                save(5002);
                assert_eq!(backups(), broken[..=i]);
                save(5003);
            }
            // the same one again
            fs::write(&path, broken[2]).unwrap();
            save(5004);
            assert_eq!(backups(), broken);
        });
    }

    #[cfg(unix)]
    #[test]
    fn unreadable_config_is_not_replaced_without_a_backup() {
        use std::os::unix::fs::PermissionsExt;
        with_config("no-backup", ONE_CLIENT, |open| {
            let config = open();
            let path = config.config_path();
            let broken = "port = 50 00\n";
            fs::write(path, broken).unwrap();
            // a backup is as private as the config
            fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
            back_up_unreadable(path).unwrap();
            let backup = path.with_file_name("config.toml.bak1");
            let mode = fs::metadata(&backup).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            // something which cannot be read at all
            fs::remove_file(path).unwrap();
            fs::create_dir(path).unwrap();
            assert!(replace(path, ONE_CLIENT).is_err());
            assert!(path.is_dir());
        });
    }

    #[cfg(unix)]
    #[test]
    fn linked_config_stays_a_link() {
        with_config("link", ONE_CLIENT, |open| {
            let mut config = open();
            let path = config.config_path().to_owned();
            let target = path.with_file_name("elsewhere.toml");
            fs::rename(&path, &target).unwrap();
            std::os::unix::fs::symlink(&target, &path).unwrap();
            config.set_port(5001);
            config.write_back();
            config.flush();
            assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
            assert!(fs::read_to_string(&target).unwrap().contains("5001"));
        });
    }
}
