use crate::arrangement;
use crate::client::ClientManager;
use crate::config::local_commit;
use crate::crypto;
use crate::edges::Link;
use crate::service_type;
use lan_mouse_ipc::{ClientHandle, DEFAULT_PORT};
use lan_mouse_proto::{Capabilities, Frame, MAX_MESSAGE_SIZE, Message, ProtoEvent};
use local_channel::mpsc::{Receiver, Sender, channel};
use rustls::pki_types::CertificateDer;
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    io,
    net::SocketAddr,
    rc::Rc,
    sync::{Arc, OnceLock, RwLock},
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::{
    net::UdpSocket,
    task::{JoinSet, spawn_local},
};
use webrtc_dtls::{
    config::{Config, ExtendedMasterSecretType},
    conn::DTLSConn,
    crypto::Certificate,
};
use webrtc_util::Conn;

#[derive(Debug, Error)]
pub(crate) enum LanMouseConnectionError {
    #[error(transparent)]
    Bind(#[from] io::Error),
    #[error(transparent)]
    Dtls(#[from] webrtc_dtls::Error),
    #[error(transparent)]
    Webrtc(#[from] webrtc_util::Error),
    #[error("not connected")]
    NotConnected,
    #[error("emulation is disabled on the target device")]
    TargetEmulationDisabled,
    #[error("Connection timed out")]
    Timeout,
    #[error("peer certificate `{0}` is not authorized")]
    Unauthorized(String),
    #[error("the peer did not accept our certificate")]
    Refused,
}

const DEFAULT_CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
/// how often the user is asked about the same unauthorized peer
const PROMPT_INTERVAL: Duration = Duration::from_secs(60);
const PING_INTERVAL: Duration = Duration::from_millis(500);
/// Close a connection nobody else looks after (input capture is disabled)
/// after this much silence.
const SILENCE_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) type AuthorizedKeys = Arc<RwLock<HashMap<String, String>>>;
type ArcConn = Arc<dyn Conn + Send + Sync>;

fn is_authorized(authorized_keys: &AuthorizedKeys, fingerprint: &str) -> bool {
    authorized_keys
        .read()
        .expect("lock")
        .contains_key(fingerprint)
}

/// Accept the peer only if the fingerprint of its certificate is authorized.
/// The fingerprint is stored in `seen` either way.
pub(crate) fn verify_peer(
    certs: &[Vec<u8>],
    authorized_keys: &AuthorizedKeys,
    seen: &OnceLock<String>,
) -> Result<(), webrtc_dtls::Error> {
    let cert = certs
        .first()
        .ok_or(webrtc_dtls::Error::ErrInvalidCertificate)?;
    if certs.len() != 1 {
        log::warn!(
            "peer sent a chain of {} certificates, only the first (leaf) is checked",
            certs.len()
        );
    }
    let fingerprint = seen.get_or_init(|| crypto::generate_fingerprint(cert));
    if is_authorized(authorized_keys, fingerprint) {
        Ok(())
    } else {
        Err(webrtc_dtls::Error::ErrVerifyDataMismatch)
    }
}

/// limits how often the user is prompted for a rejected peer
#[derive(Default)]
struct PromptThrottle(HashMap<String, Instant>);

impl PromptThrottle {
    fn allow(&mut self, fingerprint: &str, now: Instant) -> bool {
        match self.0.get(fingerprint) {
            Some(&last) if now.saturating_duration_since(last) < PROMPT_INTERVAL => false,
            _ => {
                self.0.insert(fingerprint.to_owned(), now);
                true
            }
        }
    }
}

pub(crate) struct Connected {
    pub(crate) conn: ArcConn,
    addr: SocketAddr,
    fingerprint: String,
}

pub(crate) async fn connect(
    addr: SocketAddr,
    cert: Certificate,
    authorized_keys: AuthorizedKeys,
) -> Result<Connected, (SocketAddr, LanMouseConnectionError)> {
    log::info!("connecting to {addr} ...");
    let conn = Arc::new(
        UdpSocket::bind("0.0.0.0:0")
            .await
            .map_err(|e| (addr, e.into()))?,
    );
    service_type::request_low_latency(&conn);
    conn.connect(addr).await.map_err(|e| (addr, e.into()))?;
    // Certificates are self-signed, so instead of verifying a chain, only peers
    // with an authorized fingerprint are accepted. The handshake fails before
    // anything can be sent to them.
    let seen = Arc::new(OnceLock::new());
    let verify_peer_certificate = {
        let seen = seen.clone();
        let authorized_keys = authorized_keys.clone();
        Arc::new(move |certs: &[Vec<u8>], _: &[CertificateDer<'static>]| {
            verify_peer(certs, &authorized_keys, &seen)
        })
    };
    let config = Config {
        certificates: vec![cert],
        server_name: "ignored".to_owned(),
        insecure_skip_verify: true,
        verify_peer_certificate: Some(verify_peer_certificate),
        extended_master_secret: ExtendedMasterSecretType::Require,
        ..Default::default()
    };
    let timeout = tokio::time::sleep(DEFAULT_CONNECTION_TIMEOUT);
    tokio::select! {
        _ = timeout => Err((addr, LanMouseConnectionError::Timeout)),
        result = DTLSConn::new(conn, config, true, None) => match result {
            Ok(dtls_conn) => match seen.get() {
                Some(fingerprint) => Ok(Connected {
                    conn: Arc::new(dtls_conn),
                    addr,
                    fingerprint: fingerprint.clone(),
                }),
                None => Err((addr, webrtc_dtls::Error::ErrInvalidCertificate.into())),
            },
            Err(e) => match seen.get() {
                Some(fp) if !is_authorized(&authorized_keys, fp) => {
                    Err((addr, LanMouseConnectionError::Unauthorized(fp.clone())))
                }
                // we accepted the peer, but got an alert instead of a reply
                Some(_) if e == webrtc_dtls::Error::ErrAlertFatalOrClose => {
                    Err((addr, LanMouseConnectionError::Refused))
                }
                _ => Err((addr, e.into())),
            },
        }
    }
}

/// Distinguishes a connection from earlier and later ones to the same peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ConnectionId(u64);

/// a connection to the peer of a client
struct Peer {
    id: ConnectionId,
    conn: ArcConn,
    addr: SocketAddr,
    fingerprint: String,
    since: Instant,
    last_heard: Option<Instant>,
    /// what both of us support
    capabilities: Capabilities,
}

struct Shared {
    cert: Certificate,
    client_manager: ClientManager,
    authorized_keys: AuthorizedKeys,
    /// fingerprints the user should be asked about
    rejected_tx: Sender<String>,
    prompts: RefCell<PromptThrottle>,
    /// clients the user tried to enter in vain, only for these there is a prompt
    crossed: RefCell<HashSet<ClientHandle>>,
    peers: RefCell<HashMap<ClientHandle, Peer>>,
    /// number of the attempt in progress for each client
    connecting: RefCell<HashMap<ClientHandle, u64>>,
    next_attempt: Cell<u64>,
    /// clients whose peer did not accept us in the last attempt
    refused: RefCell<HashSet<ClientHandle>>,
    recv_tx: Sender<(ClientHandle, Message)>,
}

impl Shared {
    fn is_current(&self, handle: ClientHandle, conn: &ArcConn) -> bool {
        let peers = self.peers.borrow();
        peers
            .get(&handle)
            .is_some_and(|peer| Arc::ptr_eq(&peer.conn, conn))
    }

    /// Close the connection of a client, but only if it still is `conn`.
    fn disconnect(&self, handle: ClientHandle, conn: &ArcConn) {
        if !self.is_current(handle, conn) {
            return;
        }
        let peer = self.peers.borrow_mut().remove(&handle);
        if let Some(peer) = peer {
            log::warn!("client ({handle}) @ {} connection closed", peer.addr);
            close_in_background(peer.conn);
        }
        self.client_manager.set_active_addr(handle, None);
        self.client_manager.set_alive(handle, false);
        self.client_manager.set_peer_commit(handle, None);
        let active: Vec<_> = self.peers.borrow().values().map(|p| p.addr).collect();
        log::info!("active connections: {active:?}");
    }

    /// Connect to whichever address answers first.
    async fn connect_any(
        &self,
        handle: ClientHandle,
        addrs: Vec<SocketAddr>,
    ) -> Result<Connected, LanMouseConnectionError> {
        let mut joinset = JoinSet::new();
        for addr in addrs {
            joinset.spawn_local(connect(
                addr,
                self.cert.clone(),
                self.authorized_keys.clone(),
            ));
        }
        let mut error = LanMouseConnectionError::NotConnected;
        while let Some(r) = joinset.join_next().await {
            match r.expect("join error") {
                Ok(connected) => return Ok(connected),
                Err((addr, e)) => {
                    log::warn!("failed to connect to {addr}: `{e}`");
                    match e {
                        LanMouseConnectionError::Unauthorized(fp) => self.prompt(handle, fp),
                        LanMouseConnectionError::Refused => error = e,
                        _ => {}
                    }
                }
            }
        }
        Err(error)
    }

    /// Ask the user about an unauthorized peer they tried to enter.
    fn prompt(&self, handle: ClientHandle, fingerprint: String) {
        if !self.crossed.borrow_mut().remove(&handle) {
            return;
        }
        let now = Instant::now();
        if self.prompts.borrow_mut().allow(&fingerprint, now) {
            self.rejected_tx.send(fingerprint).expect("channel closed");
        }
    }

    async fn attempt(self: Rc<Self>, handle: ClientHandle, addrs: Vec<SocketAddr>, attempt: u64) {
        log::info!("client ({handle}) connecting ... (ips: {addrs:?})");
        let result = self.connect_any(handle, addrs).await;
        // the client may have been removed or changed in the meantime
        let current = self.connecting.borrow().get(&handle) == Some(&attempt);
        if current {
            self.connecting.borrow_mut().remove(&handle);
        }
        match result {
            Ok(connected) if current => self.connected(handle, connected, ConnectionId(attempt)),
            Ok(connected) => close_in_background(connected.conn),
            Err(LanMouseConnectionError::Refused) if current => {
                self.refused.borrow_mut().insert(handle);
            }
            Err(_) => {}
        }
    }

    fn connected(self: &Rc<Self>, handle: ClientHandle, connected: Connected, id: ConnectionId) {
        let Connected {
            conn,
            addr,
            fingerprint,
        } = connected;
        log::info!("client ({handle}) connected @ {addr}");
        self.crossed.borrow_mut().remove(&handle);
        self.client_manager.set_active_addr(handle, Some(addr));
        // not before it says so on this connection
        self.client_manager.set_alive(handle, false);
        let peer = Peer {
            id,
            conn: conn.clone(),
            addr,
            fingerprint,
            since: Instant::now(),
            last_heard: None,
            // until it says so on this connection
            capabilities: Capabilities::NONE,
        };
        self.peers.borrow_mut().insert(handle, peer);

        // Do not initiate Hello from the connect side: v0.11.0 listeners break
        // their read loop on unknown EventType::Hello, tearing down the
        // connection (#559). Instead, modern listeners send Hello on Accept and
        // `receive_loop` replies with our commit hash and capabilities once it
        // receives one.

        spawn_local(self.clone().ping_loop(handle, conn.clone()));
        spawn_local(self.clone().receive_loop(handle, addr, conn));
    }

    async fn ping_loop(self: Rc<Self>, handle: ClientHandle, conn: ArcConn) {
        let ping = Message::from(ProtoEvent::Ping).encode();
        while self.is_current(handle, &conn) {
            let last_sign = {
                let peers = self.peers.borrow();
                peers.get(&handle).map(|p| p.last_heard.unwrap_or(p.since))
            };
            if last_sign.is_some_and(|last| last.elapsed() > SILENCE_TIMEOUT) {
                log::warn!("client {handle} did not respond, closing connection");
                return self.disconnect(handle, &conn);
            }
            if let Err(e) = conn.send(ping.as_ref()).await {
                log::warn!("client {handle}: send error `{e}`, closing connection");
                return self.disconnect(handle, &conn);
            }
            log::trace!("PING >->->->->- client {handle}");
            tokio::time::sleep(PING_INTERVAL).await;
        }
    }

    async fn receive_loop(self: Rc<Self>, handle: ClientHandle, addr: SocketAddr, conn: ArcConn) {
        let mut buf = [0u8; MAX_MESSAGE_SIZE];
        while let Ok(len) = conn.recv(&mut buf).await {
            // replaced by a newer connection or closed
            if !self.is_current(handle, &conn) {
                return;
            }
            if let Some(peer) = self.peers.borrow_mut().get_mut(&handle) {
                peer.last_heard = Some(Instant::now());
            }
            match Message::decode(&buf[..len]) {
                Ok(Message::Event(ProtoEvent::Pong(b))) => self.client_manager.set_alive(handle, b),
                Ok(Message::Hello {
                    commit,
                    capabilities,
                }) => {
                    self.client_manager.set_peer_commit(handle, Some(commit));
                    if let Some(peer) = self.peers.borrow_mut().get_mut(&handle) {
                        peer.capabilities = capabilities & Capabilities::ALL;
                    }
                    // Every time: a peer which repeats it has missed our reply.
                    let reply = Message::Hello {
                        commit: local_commit(),
                        capabilities: Capabilities::ALL,
                    };
                    if let Err(e) = conn.send(reply.encode().as_ref()).await {
                        log::debug!("hello reply to {addr} failed: {e}");
                    }
                }
                Ok(Message::Displays(displays)) => match arrangement::from_proto(&displays) {
                    Some(displays) => self.client_manager.set_displays(handle, displays),
                    None => log::debug!("ignoring invalid displays of client {handle}"),
                },
                Ok(message) => {
                    log::trace!("{addr} <==<==<== {message:?}");
                    self.recv_tx
                        .send((handle, message))
                        .expect("channel closed")
                }
                // Skip undecodable datagrams without dropping the
                // connection. Each DTLS recv is one framed message, so
                // skipping is safe and keeps us forward-compatible with
                // peers that send event types we don't yet know about.
                Err(e) => log::debug!("ignoring undecodable event from {addr}: {e}"),
            }
        }
        self.disconnect(handle, &conn);
    }
}

fn close_in_background(conn: ArcConn) {
    spawn_local(async move {
        let _ = conn.close().await;
    });
}

/// Connections to the peers of all clients. It never connects on its own, see
/// [`crate::edges`] for when it is told to.
pub(crate) struct LanMouseConnection {
    shared: Rc<Shared>,
    recv_rx: Receiver<(ClientHandle, Message)>,
}

impl LanMouseConnection {
    pub(crate) fn new(
        cert: Certificate,
        client_manager: ClientManager,
        authorized_keys: AuthorizedKeys,
        rejected_tx: Sender<String>,
    ) -> Self {
        let (recv_tx, recv_rx) = channel();
        let shared = Shared {
            cert,
            client_manager,
            authorized_keys,
            rejected_tx,
            prompts: Default::default(),
            crossed: Default::default(),
            peers: Default::default(),
            connecting: Default::default(),
            next_attempt: Default::default(),
            refused: Default::default(),
            recv_tx,
        };
        Self {
            shared: Rc::new(shared),
            recv_rx,
        }
    }

    pub(crate) async fn recv(&mut self) -> (ClientHandle, Message) {
        self.recv_rx.recv().await.expect("channel closed")
    }

    /// Connect in the background, unless that is already in progress. Returns
    /// `false` if no address of the peer is known.
    pub(crate) fn connect(&self, handle: ClientHandle) -> bool {
        let shared = &self.shared;
        if shared.connecting.borrow().contains_key(&handle) {
            return true;
        }
        let port = shared.client_manager.get_port(handle);
        let port = port.unwrap_or(DEFAULT_PORT);
        let addrs: Vec<_> = shared
            .client_manager
            .get_ips(handle)
            .unwrap_or_default()
            .into_iter()
            .map(|ip| SocketAddr::new(ip, port))
            .collect();
        if addrs.is_empty() {
            return false;
        }
        let attempt = shared.next_attempt.get();
        shared.next_attempt.set(attempt + 1);
        shared.connecting.borrow_mut().insert(handle, attempt);
        shared.refused.borrow_mut().remove(&handle);
        spawn_local(shared.clone().attempt(handle, addrs, attempt));
        true
    }

    /// The user tried to enter this client, but it is not reachable.
    pub(crate) fn crossed(&self, handle: ClientHandle) {
        self.shared.crossed.borrow_mut().insert(handle);
    }

    /// Close the connection of a client.
    pub(crate) fn close(&self, handle: ClientHandle) {
        let conn = {
            let peers = self.shared.peers.borrow();
            peers.get(&handle).map(|peer| peer.conn.clone())
        };
        if let Some(conn) = conn {
            self.shared.disconnect(handle, &conn);
        }
    }

    /// The client is gone or not used anymore.
    pub(crate) fn forget(&self, handle: ClientHandle) {
        self.close(handle);
        self.shared.connecting.borrow_mut().remove(&handle);
        self.shared.crossed.borrow_mut().remove(&handle);
        self.shared.refused.borrow_mut().remove(&handle);
    }

    /// State of the connection to a client. Closes it if it must not be used
    /// anymore, because the client or the authorization of its peer changed.
    pub(crate) fn link(&self, handle: ClientHandle) -> Link {
        let shared = &self.shared;
        let valid = shared.peers.borrow().get(&handle).map(|peer| {
            shared.client_manager.active_addr(handle) == Some(peer.addr)
                && is_authorized(&shared.authorized_keys, &peer.fingerprint)
        });
        if valid == Some(false) {
            log::warn!("client {handle} or its authorization changed");
            self.close(handle);
        }
        let peers = shared.peers.borrow();
        let peer = peers.get(&handle);
        Link {
            connected_since: peer.map(|p| p.since),
            last_heard: peer.and_then(|p| p.last_heard),
            alive: peer.is_some() && shared.client_manager.alive(handle),
            connecting: shared.connecting.borrow().contains_key(&handle),
            refused: shared.refused.borrow().contains(&handle),
        }
    }

    /// Whether this is an address of the client.
    pub(crate) fn is_from(&self, handle: ClientHandle, addr: SocketAddr) -> bool {
        let clients = &self.shared.client_manager;
        let active = clients.active_addr(handle).map(|active| active.ip());
        active == Some(addr.ip()) || clients.get_client(addr) == Some(handle)
    }

    /// What may be sent to the peer of a client.
    pub(crate) fn capabilities(&self, handle: ClientHandle) -> Capabilities {
        let peers = self.shared.peers.borrow();
        peers
            .get(&handle)
            .map_or(Capabilities::NONE, |peer| peer.capabilities)
    }

    pub(crate) fn id(&self, handle: ClientHandle) -> Option<ConnectionId> {
        self.shared.peers.borrow().get(&handle).map(|peer| peer.id)
    }

    /// Send on whichever connection there is.
    pub(crate) async fn send(
        &self,
        message: impl Into<Message>,
        handle: ClientHandle,
    ) -> Result<(), LanMouseConnectionError> {
        self.send_if(message.into(), handle, |_| true).await
    }

    /// Send on this connection, but not on a later one.
    pub(crate) async fn send_on(
        &self,
        id: ConnectionId,
        message: Message,
        handle: ClientHandle,
    ) -> Result<(), LanMouseConnectionError> {
        self.send_if(message, handle, |current| current == id).await
    }

    async fn send_if(
        &self,
        message: Message,
        handle: ClientHandle,
        accept: impl Fn(ConnectionId) -> bool,
    ) -> Result<(), LanMouseConnectionError> {
        let shared = &self.shared;
        let (conn, fingerprint) = {
            let peers = shared.peers.borrow();
            let peer = peers
                .get(&handle)
                .filter(|peer| accept(peer.id))
                .ok_or(LanMouseConnectionError::NotConnected)?;
            (peer.conn.clone(), peer.fingerprint.clone())
        };
        // the authorization may have been removed since connecting
        if !is_authorized(&shared.authorized_keys, &fingerprint) {
            shared.disconnect(handle, &conn);
            return Err(LanMouseConnectionError::Unauthorized(fingerprint));
        }
        // everything else, like releasing keys, does no harm
        let enters = match message {
            Message::Event(event)
            | Message::Frame(Frame {
                event: Some(event), ..
            }) => event.is_enter(),
            _ => false,
        };
        if enters && !shared.client_manager.alive(handle) {
            return Err(LanMouseConnectionError::TargetEmulationDisabled);
        }
        if let Err(e) = conn.send(message.encode().as_ref()).await {
            shared.disconnect(handle, &conn);
            return Err(e.into());
        }
        log::trace!("{message:?} >->->->->- client {handle}");
        Ok(())
    }
}

#[cfg(test)]
impl LanMouseConnection {
    /// There is a client, but no connection to it.
    pub(crate) fn unconnected() -> (Self, ClientHandle) {
        let name = vec!["ignored".to_owned()];
        let cert = Certificate::generate_self_signed(name).expect("certificate");
        let clients = ClientManager::default();
        let handle = clients.add_client();
        let authorized_keys = AuthorizedKeys::default();
        let peer = ("fingerprint".to_owned(), "peer".to_owned());
        authorized_keys.write().unwrap().extend([peer]);
        let (rejected_tx, _) = channel();
        let connection = Self::new(cert, clients, authorized_keys, rejected_tx);
        (connection, handle)
    }

    /// Replace the connection to a client by one without a network, whose other
    /// end is returned. The peer supports everything, and has responded at `now`.
    pub(crate) fn replace(&self, handle: ClientHandle, now: Instant) -> ArcConn {
        self.replace_with(handle, now, Capabilities::ALL)
    }

    /// The same with a peer which only supports this.
    pub(crate) fn replace_with(
        &self,
        handle: ClientHandle,
        now: Instant,
        capabilities: Capabilities,
    ) -> ArcConn {
        let shared = &self.shared;
        let (conn, other) = webrtc_util::conn::conn_pipe::pipe();
        let id = shared.next_attempt.get();
        shared.next_attempt.set(id + 1);
        let addr = SocketAddr::from(([127, 0, 0, 1], 1));
        let peer = Peer {
            id: ConnectionId(id),
            conn: Arc::new(conn),
            addr,
            fingerprint: "fingerprint".to_owned(),
            since: now,
            last_heard: Some(now),
            capabilities,
        };
        shared.peers.borrow_mut().insert(handle, peer);
        shared.client_manager.set_active_addr(handle, Some(addr));
        shared.client_manager.set_alive(handle, true);
        Arc::new(other)
    }
}

#[cfg(test)]
mod tests {
    // the `verify_peer` tests are adapted from upstream PR #533 by Joel Cranston
    use super::*;
    use webrtc_util::conn::Listener;

    fn peer_cert() -> Vec<u8> {
        let cert =
            Certificate::generate_self_signed(vec!["ignored".to_owned()]).expect("certificate");
        cert.certificate[0].to_vec()
    }

    #[test]
    fn verify_peer_accepts_authorized_fingerprint() {
        let cert = peer_cert();
        let fingerprint = crypto::generate_fingerprint(&cert);
        let authorized: AuthorizedKeys = Default::default();
        authorized
            .write()
            .unwrap()
            .insert(fingerprint, "peer".to_owned());
        assert!(verify_peer(&[cert], &authorized, &OnceLock::new()).is_ok());
    }

    #[test]
    fn verify_peer_rejects_unknown_and_revoked_fingerprints() {
        let cert = peer_cert();
        let fingerprint = crypto::generate_fingerprint(&cert);
        let authorized: AuthorizedKeys = Default::default();
        let seen = OnceLock::new();
        assert!(verify_peer(std::slice::from_ref(&cert), &authorized, &seen).is_err());
        assert_eq!(seen.get(), Some(&fingerprint));

        authorized
            .write()
            .unwrap()
            .insert(fingerprint.clone(), "peer".to_owned());
        assert!(verify_peer(std::slice::from_ref(&cert), &authorized, &seen).is_ok());
        authorized.write().unwrap().remove(&fingerprint);
        assert!(verify_peer(&[cert], &authorized, &seen).is_err());
    }

    #[test]
    fn verify_peer_rejects_missing_certificate() {
        let authorized: AuthorizedKeys = Default::default();
        assert!(verify_peer(&[], &authorized, &OnceLock::new()).is_err());
    }

    /// Handshake between the production `connect()` and a server configured like
    /// the listener, over loopback.
    struct Handshake {
        server_fingerprint: String,
        client: Result<Connected, (SocketAddr, LanMouseConnectionError)>,
        /// connection as seen by the server, if one was established
        server: Option<Arc<dyn Conn + Send + Sync>>,
        /// fingerprint of the certificate the client presented, if it got that far
        client_seen: Option<String>,
        /// receives on behalf of `server`, so it has to stay alive
        _listener: Box<dyn Listener>,
    }

    async fn handshake(authorize_server: bool) -> Handshake {
        let certificate =
            || Certificate::generate_self_signed(vec!["ignored".to_owned()]).expect("certificate");
        let (client_cert, server_cert) = (certificate(), certificate());
        let client_fingerprint = crypto::certificate_fingerprint(&client_cert);
        let server_fingerprint = crypto::certificate_fingerprint(&server_cert);

        // the server always accepts the client, only the client's decision counts
        let known_clients: AuthorizedKeys = Default::default();
        known_clients
            .write()
            .unwrap()
            .insert(client_fingerprint, "client".to_owned());
        let client_seen = Arc::new(OnceLock::new());
        let verify_client = {
            let client_seen = client_seen.clone();
            Arc::new(move |certs: &[Vec<u8>], _: &[CertificateDer<'static>]| {
                verify_peer(certs, &known_clients, &client_seen)
            })
        };
        let config = crate::listen::server_config(server_cert, verify_client);
        let listener = webrtc_dtls::listener::listen("127.0.0.1:0", config)
            .await
            .expect("listen");
        let addr = listener.addr().await.expect("addr");

        let authorized: AuthorizedKeys = Default::default();
        if authorize_server {
            authorized
                .write()
                .unwrap()
                .insert(server_fingerprint.clone(), "server".to_owned());
        }
        let (client, server) = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
            tokio::join!(connect(addr, client_cert, authorized), listener.accept())
        })
        .await
        .expect("handshake must finish on both ends");

        Handshake {
            server_fingerprint,
            client,
            server: server.ok().map(|(conn, _)| conn),
            client_seen: client_seen.get().cloned(),
            _listener: Box::new(listener),
        }
    }

    const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);

    #[tokio::test]
    async fn authorized_peer_connects_and_receives_data() {
        let handshake = handshake(true).await;
        let Ok(client) = handshake.client else {
            panic!("authorized peer was rejected");
        };
        assert_eq!(client.fingerprint, handshake.server_fingerprint);
        let server = handshake.server.expect("connection");

        let ping = Message::from(ProtoEvent::Ping).encode();
        client.conn.send(ping.as_ref()).await.expect("send");
        let mut received = [0u8; MAX_MESSAGE_SIZE];
        let n = tokio::time::timeout(HANDSHAKE_TIMEOUT, server.recv(&mut received))
            .await
            .expect("no data received")
            .expect("recv");
        assert_eq!(&received[..n], ping.as_ref());
    }

    #[tokio::test]
    async fn unauthorized_peer_is_rejected_during_the_handshake() {
        let handshake = handshake(false).await;
        match handshake.client {
            Err((_, LanMouseConnectionError::Unauthorized(fingerprint))) => {
                assert_eq!(fingerprint, handshake.server_fingerprint)
            }
            Err((_, e)) => panic!("unexpected error: {e}"),
            Ok(_) => panic!("unauthorized peer was accepted"),
        }
        // Without a completed handshake there are no keys for application data,
        // so the server cannot have received any. It did not even get to see
        // the certificate of the client.
        assert!(handshake.server.is_none());
        assert_eq!(handshake.client_seen, None);
    }

    #[test]
    fn reconnect_attempts_do_not_flood_the_user() {
        let mut throttle = PromptThrottle::default();
        let start = Instant::now();
        assert!(throttle.allow("a", start));
        assert!(!throttle.allow("a", start + Duration::from_secs(1)));
        assert!(throttle.allow("b", start + Duration::from_secs(1)));
        assert!(throttle.allow("a", start + PROMPT_INTERVAL));
    }
}
