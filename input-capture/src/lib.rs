use std::{
    collections::{HashMap, HashSet, VecDeque},
    fmt,
    mem::swap,
    sync::{Arc, Mutex},
    task::{Poll, ready},
    time::Instant,
};

use async_trait::async_trait;
use futures::StreamExt;
use futures_core::Stream;

use input_event::{Event, KeyboardEvent, Wheel, scancode};

pub use error::{CaptureCreationError, CaptureError, InputCaptureError};

#[cfg(target_os = "macos")]
pub use macos::report_captures_to;

pub mod error;

#[cfg(libei)]
mod libei;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(layer_shell)]
mod layer_shell;

#[cfg(windows)]
mod windows;

#[cfg(x11)]
mod x11;

// only macOS uses these so far, but they are tested everywhere
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod gate;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod push;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod tap_health;

// only Windows needs this, but it is tested everywhere
#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
mod wheel;

/// fallback input capture (does not produce events)
mod dummy;

pub type CaptureHandle = u64;

#[derive(Copy, Clone, Debug, PartialEq)]
pub enum CaptureEvent {
    /// capture on this capture handle is now active
    Begin,
    /// input event coming from capture handle
    Input(Event),
    /// Scrolling on Windows. Which event it becomes depends on what the peer
    /// supports.
    Wheel(Wheel),
    /// the backend released the capture on its own, e.g. because the release
    /// bind was pressed or the consumer was too slow
    Released,
    /// an edge was crossed which is not open, see
    /// [`InputCapture::set_open`]. Nothing is captured.
    Crossed,
}

impl fmt::Display for CaptureEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaptureEvent::Begin => write!(f, "begin capture"),
            CaptureEvent::Input(e) => write!(f, "{e}"),
            CaptureEvent::Wheel(wheel) => write!(f, "{wheel:?}"),
            CaptureEvent::Released => write!(f, "capture released"),
            CaptureEvent::Crossed => write!(f, "crossed closed position"),
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, Hash, PartialEq)]
pub enum Position {
    Left,
    Right,
    Top,
    Bottom,
}

impl Position {
    pub fn opposite(&self) -> Self {
        match self {
            Position::Left => Self::Right,
            Position::Right => Self::Left,
            Position::Top => Self::Bottom,
            Position::Bottom => Self::Top,
        }
    }
}

impl fmt::Display for Position {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let pos = match self {
            Position::Left => "left",
            Position::Right => "right",
            Position::Top => "top",
            Position::Bottom => "bottom",
        };
        write!(f, "{pos}")
    }
}

/// where the cursor crossed an edge
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CrossedAt {
    /// the side of our displays
    pub pos: Position,
    pub x: i32,
    pub y: i32,
}

/// Bounds of a display. The same coordinates are used for the cursor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Display {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// The displays of this device, `None` if this system does not tell. Then only whole
/// sides can be captured.
pub fn displays() -> Option<Vec<Display>> {
    #[cfg(target_os = "macos")]
    return macos::displays();
    #[cfg(not(target_os = "macos"))]
    None
}

/// a part of an edge on one side of our displays
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Barrier {
    pub pos: Position,
    /// where the edge is
    pub at: i32,
    /// from where to where, without the end
    pub from: i32,
    pub to: i32,
}

/// Where a capture begins, for backends which know the displays.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Edge {
    pub barriers: Vec<Barrier>,
    /// This whole side as well, except for what belongs to the barriers of others.
    pub whole: Option<Position>,
    /// Comes before all other captures.
    pub first: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Backend {
    #[cfg(libei)]
    InputCapturePortal,
    #[cfg(layer_shell)]
    LayerShell,
    #[cfg(x11)]
    X11,
    #[cfg(windows)]
    Windows,
    #[cfg(target_os = "macos")]
    MacOs,
    Dummy,
}

impl fmt::Display for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(libei)]
            Backend::InputCapturePortal => write!(f, "input-capture-portal"),
            #[cfg(layer_shell)]
            Backend::LayerShell => write!(f, "layer-shell"),
            #[cfg(x11)]
            Backend::X11 => write!(f, "X11"),
            #[cfg(windows)]
            Backend::Windows => write!(f, "windows"),
            #[cfg(target_os = "macos")]
            Backend::MacOs => write!(f, "MacOS"),
            Backend::Dummy => write!(f, "dummy"),
        }
    }
}

pub struct InputCapture {
    /// capture backend
    capture: Box<dyn Capture>,
    /// keys pressed by active capture
    pressed_keys: HashSet<scancode::Linux>,
    /// map from position to ids
    position_map: HashMap<Position, Vec<CaptureHandle>>,
    /// map from id to position
    id_map: HashMap<CaptureHandle, Position>,
    /// what [`InputCapture::arrange`] was told
    edges: HashMap<CaptureHandle, Edge>,
    /// pending events
    pending: VecDeque<(CaptureHandle, CaptureEvent)>,
}

/// identifies the window that portal dialogs are attached to
#[cfg(libei)]
pub use ashpd::WindowIdentifierType as WindowIdentifier;

/// no portal backend available -> there is never a window to attach to
#[cfg(not(libei))]
#[derive(Clone, Debug)]
pub enum WindowIdentifier {}

impl InputCapture {
    /// create a new client with the given id
    pub async fn create(&mut self, id: CaptureHandle, pos: Position) -> Result<(), CaptureError> {
        assert!(!self.id_map.contains_key(&id));

        self.id_map.insert(id, pos);
        let whole = Edge {
            whole: Some(pos),
            ..Default::default()
        };
        self.arrange(id, whole);

        if let Some(v) = self.position_map.get_mut(&pos) {
            v.push(id);
            Ok(())
        } else {
            self.position_map.insert(pos, vec![id]);
            self.capture.create(pos).await
        }
    }

    /// destroy the client with the given id, if it exists
    pub async fn destroy(&mut self, id: CaptureHandle) -> Result<(), CaptureError> {
        let pos = self
            .id_map
            .remove(&id)
            .expect("no position for this handle");

        self.edges.remove(&id);
        self.capture.set_edges(&self.edges);

        log::debug!("destroying capture {id} @ {pos}");
        let remaining = self.position_map.get_mut(&pos).expect("id vector");
        remaining.retain(|&i| i != id);
        self.pending.retain(|&(h, _)| h != id);

        log::debug!("remaining ids @ {pos}: {remaining:?}");
        if remaining.is_empty() {
            log::debug!("destroying capture @ {pos} - no remaining ids");
            self.position_map.remove(&pos);
            self.capture.destroy(pos).await?;
        }
        Ok(())
    }

    /// release mouse
    pub async fn release(&mut self) -> Result<(), CaptureError> {
        self.pressed_keys.clear();
        self.pending.clear();
        self.capture.release().await
    }

    /// Tell the backend that the consumer of this stream is still making
    /// progress. Backends which can lock the user out of their machine release
    /// the capture and refuse new ones unless this is called at least every
    /// few hundred milliseconds. Call it from the loop that consumes the events.
    pub fn renew_lease(&mut self) {
        self.capture.renew_lease();
    }

    /// Change where a capture begins. Until then it is the whole side it was created
    /// with, and backends which do not support this never use anything else.
    pub fn arrange(&mut self, id: CaptureHandle, edge: Edge) {
        self.edges.insert(id, edge);
        self.capture.set_edges(&self.edges);
    }

    /// Whether crossing the edge of this capture may capture input. All start
    /// out closed, and closing one releases a capture there.
    ///
    /// Only the macOS backend supports this: it reports a
    /// [`CaptureEvent::Crossed`] for a closed one. The others capture
    /// regardless, so on [`CaptureEvent::Begin`] the consumer has to release
    /// the capture itself.
    pub fn set_open(&mut self, id: CaptureHandle, open: bool) {
        self.capture.set_open(id, open);
    }

    /// Whether [`CaptureEvent::Begin`] and [`CaptureEvent::Crossed`] are only about the
    /// capture they are returned with, not about all at its position.
    pub fn is_exact(&self) -> bool {
        self.capture.source().is_some()
    }

    /// Where the cursor crossed the edge, after [`CaptureEvent::Begin`] or
    /// [`CaptureEvent::Crossed`]. `None` if the backend does not know.
    pub fn crossed_at(&self) -> Option<CrossedAt> {
        self.capture.crossed_at()
    }

    /// Put the cursor here, after a release. Not supported by all backends.
    pub fn place_cursor(&mut self, x: i32, y: i32) {
        self.capture.place_cursor(x, y);
    }

    /// Keys which release the capture when held together, for backends which
    /// can detect that without the consumer.
    pub fn set_release_bind(&mut self, keys: &[scancode::Linux]) {
        self.capture.set_release_bind(keys);
    }

    /// Whether to remember when events are captured, for
    /// [`InputCapture::captured_at`].
    pub fn measure(&mut self, measure: bool) {
        self.capture.measure(measure);
    }

    /// When the last event returned by this stream was intercepted. Only known
    /// on macOS and if requested by [`InputCapture::measure`].
    pub fn captured_at(&self) -> Option<Instant> {
        self.capture.captured_at()
    }

    /// Drain and return every key the capture has forwarded as
    /// down-but-not-up. The caller is expected to synthesize key-up
    /// events to the remote peer for each — otherwise the peer
    /// retains phantom-held keys after capture is released. The
    /// canonical case is the release-bind chord
    /// (Ctrl+Shift+Alt+Meta): the down events were sent while
    /// capture was active, but the matching up events arrive after
    /// the local tap has flipped to passthrough and never reach
    /// the peer.
    pub fn take_pressed_keys(&mut self) -> HashSet<scancode::Linux> {
        std::mem::take(&mut self.pressed_keys)
    }

    /// destroy the input capture
    pub async fn terminate(&mut self) -> Result<(), CaptureError> {
        self.capture.terminate().await
    }

    /// creates a new [`InputCapture`]
    pub async fn new(
        backend: Option<Backend>,
        window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
    ) -> Result<Self, CaptureCreationError> {
        let capture = create(backend, window_identifier).await?;
        Ok(Self {
            capture,
            id_map: Default::default(),
            edges: Default::default(),
            pending: Default::default(),
            position_map: Default::default(),
            pressed_keys: HashSet::new(),
        })
    }

    /// check whether the given keys are pressed
    pub fn keys_pressed(&self, keys: &[scancode::Linux]) -> bool {
        keys.iter().all(|k| self.pressed_keys.contains(k))
    }

    fn update_pressed_keys(&mut self, key: u32, state: u8) {
        if let Ok(scancode) = scancode::Linux::try_from(key) {
            match state {
                1 => self.pressed_keys.insert(scancode),
                _ => self.pressed_keys.remove(&scancode),
            };
        }
    }
}

impl Stream for InputCapture {
    type Item = Result<(CaptureHandle, CaptureEvent), CaptureError>;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> Poll<Option<Self::Item>> {
        if let Some(e) = self.pending.pop_front() {
            return Poll::Ready(Some(Ok(e)));
        }

        // ready
        let event = ready!(self.capture.poll_next_unpin(cx));

        // stream closed
        let event = match event {
            Some(e) => e,
            None => return Poll::Ready(None),
        };

        // error occurred
        let (pos, event) = match event {
            Ok(e) => e,
            Err(e) => return Poll::Ready(Some(Err(e))),
        };

        // handle key presses
        if let CaptureEvent::Input(Event::Keyboard(KeyboardEvent::Key { key, state, .. })) = event {
            self.update_pressed_keys(key, state);
        }

        if let Some(id) = self.capture.source() {
            return Poll::Ready(Some(Ok((id, event))));
        }

        // not tied to a client, the handle is meaningless
        if event == CaptureEvent::Released {
            let handle = self.position_map.get(&pos).and_then(|ids| ids.first());
            return Poll::Ready(Some(Ok((handle.copied().unwrap_or_default(), event))));
        }

        // about the position, not about a particular client there
        if event == CaptureEvent::Crossed {
            if let Some(&id) = self.position_map.get(&pos).and_then(|ids| ids.first()) {
                return Poll::Ready(Some(Ok((id, event))));
            }
        }

        let len = self
            .position_map
            .get(&pos)
            .map(|ids| ids.len())
            .unwrap_or(0);

        match len {
            0 => {
                // nobody is interested, look for the next event
                cx.waker().wake_by_ref();
                Poll::Pending
            }
            1 => Poll::Ready(Some(Ok((
                self.position_map.get(&pos).expect("no id")[0],
                event,
            )))),
            _ => {
                let mut position_map = HashMap::new();
                swap(&mut self.position_map, &mut position_map);
                {
                    for &id in position_map.get(&pos).expect("position") {
                        self.pending.push_back((id, event));
                    }
                }
                swap(&mut self.position_map, &mut position_map);

                Poll::Ready(Some(Ok(self.pending.pop_front().expect("event"))))
            }
        }
    }
}

#[async_trait]
trait Capture: Stream<Item = Result<(Position, CaptureEvent), CaptureError>> + Unpin {
    /// create a new client with the given id
    async fn create(&mut self, pos: Position) -> Result<(), CaptureError>;

    /// destroy the client with the given id, if it exists
    async fn destroy(&mut self, pos: Position) -> Result<(), CaptureError>;

    /// release mouse
    async fn release(&mut self) -> Result<(), CaptureError>;

    /// destroy the input capture
    async fn terminate(&mut self) -> Result<(), CaptureError>;

    /// see [`InputCapture::renew_lease`]
    fn renew_lease(&mut self) {}

    /// see [`InputCapture::arrange`]
    fn set_edges(&mut self, _edges: &HashMap<CaptureHandle, Edge>) {}

    /// see [`InputCapture::set_open`]
    fn set_open(&mut self, _id: CaptureHandle, _open: bool) {}

    /// The capture to which the last item belongs, if the backend tells those at a
    /// position apart.
    fn source(&self) -> Option<CaptureHandle> {
        None
    }

    /// see [`InputCapture::crossed_at`]
    fn crossed_at(&self) -> Option<CrossedAt> {
        None
    }

    /// see [`InputCapture::place_cursor`]
    fn place_cursor(&mut self, _x: i32, _y: i32) {}

    /// see [`InputCapture::set_release_bind`]
    fn set_release_bind(&mut self, _keys: &[scancode::Linux]) {}

    /// see [`InputCapture::measure`]
    fn measure(&mut self, _measure: bool) {}

    /// see [`InputCapture::captured_at`]
    fn captured_at(&self) -> Option<Instant> {
        None
    }
}

async fn create_backend(
    backend: Backend,
    _window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
) -> Result<Box<dyn Capture>, CaptureCreationError> {
    match backend {
        #[cfg(libei)]
        Backend::InputCapturePortal => Ok(Box::new(
            libei::LibeiInputCapture::new(_window_identifier).await?,
        )),
        #[cfg(layer_shell)]
        Backend::LayerShell => Ok(Box::new(layer_shell::LayerShellInputCapture::new()?)),
        #[cfg(x11)]
        Backend::X11 => Ok(Box::new(x11::X11InputCapture::new()?)),
        #[cfg(windows)]
        Backend::Windows => Ok(Box::new(windows::WindowsInputCapture::new())),
        #[cfg(target_os = "macos")]
        Backend::MacOs => Ok(Box::new(macos::MacOSInputCapture::new().await?)),
        Backend::Dummy => Ok(Box::new(dummy::DummyInputCapture::new())),
    }
}

async fn create(
    backend: Option<Backend>,
    window_identifier: Arc<Mutex<Option<WindowIdentifier>>>,
) -> Result<Box<dyn Capture>, CaptureCreationError> {
    if let Some(backend) = backend {
        let b = create_backend(backend, window_identifier).await;
        if b.is_ok() {
            log::info!("using capture backend: {backend}");
        }
        return b;
    }

    for backend in [
        #[cfg(libei)]
        Backend::InputCapturePortal,
        #[cfg(layer_shell)]
        Backend::LayerShell,
        #[cfg(x11)]
        Backend::X11,
        #[cfg(windows)]
        Backend::Windows,
        #[cfg(target_os = "macos")]
        Backend::MacOs,
    ] {
        match create_backend(backend, window_identifier.clone()).await {
            Ok(b) => {
                log::info!("using capture backend: {backend}");
                return Ok(b);
            }
            Err(e) if e.cancelled_by_user() || e.permission_missing() => return Err(e),
            Err(e) => log::warn!("{backend} input capture backend unavailable: {e}"),
        }
    }
    Err(CaptureCreationError::NoAvailableBackend)
}
