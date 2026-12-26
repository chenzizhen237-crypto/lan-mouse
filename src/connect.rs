use crate::client::ClientManager;
use crate::config::local_commit;
use crate::crypto;
use lan_mouse_ipc::{ClientHandle, DEFAULT_PORT};
use lan_mouse_proto::{MAX_EVENT_SIZE, ProtoEvent};
use local_channel::mpsc::{Receiver, Sender, channel};
use rustls::pki_types::CertificateDer;
use std::{
    cell::RefCell,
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
    sync::Mutex,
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
}

const DEFAULT_CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);
/// how often the user is asked about the same unauthorized peer
const PROMPT_INTERVAL: Duration = Duration::from_secs(60);

type AuthorizedKeys = Arc<RwLock<HashMap<String, String>>>;
type Conns = Rc<Mutex<HashMap<SocketAddr, Arc<dyn Conn + Send + Sync>>>>;

fn is_authorized(authorized_keys: &AuthorizedKeys, fingerprint: &str) -> bool {
    authorized_keys
        .read()
        .expect("lock")
        .contains_key(fingerprint)
}

/// Accept the peer only if the fingerprint of its certificate is authorized.
/// The fingerprint is stored in `seen` either way.
fn verify_peer(
    certs: &[Vec<u8>],
    authorized_keys: &AuthorizedKeys,
    seen: &OnceLock<String>,
) -> Result<(), webrtc_dtls::Error> {
    let cert = certs
        .first()
        .ok_or(webrtc_dtls::Error::ErrInvalidCertificate)?;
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

/// what decides whether a peer may receive our input
#[derive(Clone)]
struct Trust {
    authorized_keys: AuthorizedKeys,
    /// fingerprint of the certificate of each connected peer
    peers: Rc<RefCell<HashMap<SocketAddr, String>>>,
    /// fingerprints the user should be asked about
    rejected_tx: Sender<String>,
    prompts: Rc<RefCell<PromptThrottle>>,
}

struct Connected {
    conn: Arc<dyn Conn + Sync + Send>,
    addr: SocketAddr,
    fingerprint: String,
}

async fn connect(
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
                _ => Err((addr, e.into())),
            },
        }
    }
}

async fn connect_any(
    addrs: &[SocketAddr],
    cert: Certificate,
    trust: &Trust,
) -> Result<Connected, LanMouseConnectionError> {
    let mut joinset = JoinSet::new();
    for &addr in addrs {
        joinset.spawn_local(connect(addr, cert.clone(), trust.authorized_keys.clone()));
    }
    loop {
        match joinset.join_next().await {
            None => return Err(LanMouseConnectionError::NotConnected),
            Some(r) => match r.expect("join error") {
                Ok(conn) => return Ok(conn),
                Err((a, e)) => {
                    log::warn!("failed to connect to {a}: `{e}`");
                    if let LanMouseConnectionError::Unauthorized(fingerprint) = e {
                        let now = Instant::now();
                        if trust.prompts.borrow_mut().allow(&fingerprint, now) {
                            trust.rejected_tx.send(fingerprint).expect("channel closed");
                        }
                    }
                }
            },
        };
    }
}

pub(crate) struct LanMouseConnection {
    cert: Certificate,
    client_manager: ClientManager,
    conns: Conns,
    trust: Trust,
    /// when each peer was last heard from
    last_heard: Rc<RefCell<HashMap<SocketAddr, Instant>>>,
    connecting: Rc<Mutex<HashSet<ClientHandle>>>,
    recv_rx: Receiver<(ClientHandle, ProtoEvent)>,
    recv_tx: Sender<(ClientHandle, ProtoEvent)>,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
}

impl LanMouseConnection {
    pub(crate) fn new(
        cert: Certificate,
        client_manager: ClientManager,
        authorized_keys: AuthorizedKeys,
        rejected_tx: Sender<String>,
    ) -> Self {
        let (recv_tx, recv_rx) = channel();
        Self {
            cert,
            client_manager,
            conns: Default::default(),
            trust: Trust {
                authorized_keys,
                peers: Default::default(),
                rejected_tx,
                prompts: Default::default(),
            },
            last_heard: Default::default(),
            connecting: Default::default(),
            recv_rx,
            recv_tx,
            ping_response: Default::default(),
        }
    }

    pub(crate) async fn recv(&mut self) -> (ClientHandle, ProtoEvent) {
        self.recv_rx.recv().await.expect("channel closed")
    }

    pub(crate) fn last_heard(&self, handle: ClientHandle) -> Option<Instant> {
        let addr = self.client_manager.active_addr(handle)?;
        self.last_heard.borrow().get(&addr).copied()
    }

    pub(crate) async fn send(
        &self,
        event: ProtoEvent,
        handle: ClientHandle,
    ) -> Result<(), LanMouseConnectionError> {
        let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = event.into();
        let buf = &buf[..len];
        if let Some(addr) = self.client_manager.active_addr(handle) {
            let conn = {
                let conns = self.conns.lock().await;
                conns.get(&addr).cloned()
            };
            if let Some(conn) = conn {
                // the authorization may have been removed since connecting
                let fingerprint = self.trust.peers.borrow().get(&addr).cloned();
                if let Some(fp) = fingerprint {
                    if !is_authorized(&self.trust.authorized_keys, &fp) {
                        let _ = conn.close().await;
                        disconnect(&self.client_manager, handle, addr, &self.conns).await;
                        return Err(LanMouseConnectionError::Unauthorized(fp));
                    }
                }
                if !self.client_manager.alive(handle) {
                    return Err(LanMouseConnectionError::TargetEmulationDisabled);
                }
                match conn.send(buf).await {
                    Ok(_) => {}
                    Err(e) => {
                        log::warn!("client {handle} failed to send: {e}");
                        disconnect(&self.client_manager, handle, addr, &self.conns).await;
                    }
                }
                log::trace!("{event} >->->->->- {addr}");
                return Ok(());
            }
        }

        // check if we are already trying to connect
        let mut connecting = self.connecting.lock().await;
        if !connecting.contains(&handle) {
            connecting.insert(handle);
            // connect in the background
            spawn_local(connect_to_handle(
                self.client_manager.clone(),
                self.cert.clone(),
                handle,
                self.conns.clone(),
                self.connecting.clone(),
                self.recv_tx.clone(),
                self.ping_response.clone(),
                self.trust.clone(),
                self.last_heard.clone(),
            ));
        }
        Err(LanMouseConnectionError::NotConnected)
    }
}

#[allow(clippy::too_many_arguments)]
async fn connect_to_handle(
    client_manager: ClientManager,
    cert: Certificate,
    handle: ClientHandle,
    conns: Conns,
    connecting: Rc<Mutex<HashSet<ClientHandle>>>,
    tx: Sender<(ClientHandle, ProtoEvent)>,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
    trust: Trust,
    last_heard: Rc<RefCell<HashMap<SocketAddr, Instant>>>,
) -> Result<(), LanMouseConnectionError> {
    log::info!("client {handle} connecting ...");
    // sending did not work, figure out active conn.
    if let Some(addrs) = client_manager.get_ips(handle) {
        let port = client_manager.get_port(handle).unwrap_or(DEFAULT_PORT);
        let addrs = addrs
            .into_iter()
            .map(|a| SocketAddr::new(a, port))
            .collect::<Vec<_>>();
        log::info!("client ({handle}) connecting ... (ips: {addrs:?})");
        let res = connect_any(&addrs, cert, &trust).await;
        let Connected {
            conn,
            addr,
            fingerprint,
        } = match res {
            Ok(c) => c,
            Err(e) => {
                connecting.lock().await.remove(&handle);
                return Err(e);
            }
        };
        log::info!("client ({handle}) connected @ {addr}");
        client_manager.set_active_addr(handle, Some(addr));
        trust.peers.borrow_mut().insert(addr, fingerprint);
        conns.lock().await.insert(addr, conn.clone());
        connecting.lock().await.remove(&handle);

        // Do not initiate Hello from the connect side: v0.11.0 listeners break
        // their read loop on unknown EventType::Hello, tearing down the
        // connection (#559). Instead, modern listeners send Hello on Accept and
        // `receive_loop` replies with our commit hash once it receives one.

        // poll connection for active
        spawn_local(ping_pong(addr, conn.clone(), ping_response.clone()));

        // receiver
        spawn_local(receive_loop(
            client_manager,
            handle,
            addr,
            conn,
            conns,
            tx,
            ping_response.clone(),
            last_heard,
        ));
        return Ok(());
    }
    connecting.lock().await.remove(&handle);
    Err(LanMouseConnectionError::NotConnected)
}

async fn ping_pong(
    addr: SocketAddr,
    conn: Arc<dyn Conn + Send + Sync>,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
) {
    loop {
        let (buf, len) = ProtoEvent::Ping.into();

        // send 4 pings, at least one must be answered
        for _ in 0..4 {
            if let Err(e) = conn.send(&buf[..len]).await {
                log::warn!("{addr}: send error `{e}`, closing connection");
                let _ = conn.close().await;
                break;
            }
            log::trace!("PING >->->->->- {addr}");

            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        if !ping_response.borrow_mut().remove(&addr) {
            log::warn!("{addr} did not respond, closing connection");
            let _ = conn.close().await;
            return;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn receive_loop(
    client_manager: ClientManager,
    handle: ClientHandle,
    addr: SocketAddr,
    conn: Arc<dyn Conn + Send + Sync>,
    conns: Conns,
    tx: Sender<(ClientHandle, ProtoEvent)>,
    ping_response: Rc<RefCell<HashSet<SocketAddr>>>,
    last_heard: Rc<RefCell<HashMap<SocketAddr, Instant>>>,
) {
    let mut buf = [0u8; MAX_EVENT_SIZE];
    let mut sent_hello = false;
    while conn.recv(&mut buf).await.is_ok() {
        match buf.try_into() {
            Ok(event) => {
                log::trace!("{addr} <==<==<== {event}");
                last_heard.borrow_mut().insert(addr, Instant::now());
                match event {
                    ProtoEvent::Pong(b) => {
                        client_manager.set_active_addr(handle, Some(addr));
                        client_manager.set_alive(handle, b);
                        ping_response.borrow_mut().insert(addr);
                    }
                    ProtoEvent::Hello { commit } => {
                        client_manager.set_peer_commit(handle, Some(commit));
                        if !sent_hello {
                            sent_hello = true;
                            let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = ProtoEvent::Hello {
                                commit: local_commit(),
                            }
                            .into();
                            if let Err(e) = conn.send(&buf[..len]).await {
                                log::debug!("hello reply to {addr} failed: {e}");
                            }
                        }
                    }
                    event => tx.send((handle, event)).expect("channel closed"),
                }
            }
            // Skip undecodable datagrams without dropping the
            // connection. Each DTLS recv is one framed message, so
            // skipping is safe and keeps us forward-compatible with
            // peers that send event types we don't yet know about.
            Err(e) => log::debug!("ignoring undecodable event from {addr}: {e}"),
        }
    }
    log::warn!("recv error");
    disconnect(&client_manager, handle, addr, &conns).await;
}

async fn disconnect(
    client_manager: &ClientManager,
    handle: ClientHandle,
    addr: SocketAddr,
    conns: &Mutex<HashMap<SocketAddr, Arc<dyn Conn + Send + Sync>>>,
) {
    log::warn!("client ({handle}) @ {addr} connection closed");
    conns.lock().await.remove(&addr);
    client_manager.set_active_addr(handle, None);
    client_manager.set_peer_commit(handle, None);
    let active: Vec<SocketAddr> = conns.lock().await.keys().copied().collect();
    log::info!("active connections: {active:?}");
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

        let (buf, len): ([u8; MAX_EVENT_SIZE], usize) = ProtoEvent::Ping.into();
        client.conn.send(&buf[..len]).await.expect("send");
        let mut received = [0u8; MAX_EVENT_SIZE];
        let n = tokio::time::timeout(HANDSHAKE_TIMEOUT, server.recv(&mut received))
            .await
            .expect("no data received")
            .expect("recv");
        assert_eq!(received[..n], buf[..len]);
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
