use futures::{Stream, StreamExt};
use lan_mouse_proto::{MAX_MESSAGE_SIZE, Message};
use local_channel::mpsc::{Receiver, Sender, channel};
use rustls::pki_types::CertificateDer;
use std::{
    net::SocketAddr,
    rc::Rc,
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use thiserror::Error;
use tokio::{
    sync::Mutex as AsyncMutex,
    task::{JoinHandle, JoinSet, spawn_local},
};
use webrtc_dtls::{
    config::{ClientAuthType::RequireAnyClientCert, Config, ExtendedMasterSecretType},
    conn::DTLSConn,
    crypto::Certificate,
};
use webrtc_util::{
    Conn, Error,
    conn::{Listener, conn_udp_listener::ListenConfig},
};

use crate::{
    connect::{AuthorizedKeys, verify_peer},
    latency,
};

/// a peer which did not finish its handshake after this time is gone
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HANDSHAKES: usize = 32;
/// first byte of a DTLS record belonging to a handshake
const HANDSHAKE_RECORD: u8 = 22;

#[derive(Error, Debug)]
pub enum ListenerCreationError {
    #[error(transparent)]
    WebrtcUtil(#[from] webrtc_util::Error),
    #[error(transparent)]
    WebrtcDtls(#[from] webrtc_dtls::Error),
}

type ArcConn = Arc<dyn Conn + Send + Sync>;

pub(crate) enum ListenEvent {
    Msg {
        message: Message,
        addr: SocketAddr,
        /// only for statistics
        received: Option<Instant>,
    },
    Accept {
        addr: SocketAddr,
        fingerprint: String,
    },
    Rejected {
        fingerprint: String,
    },
    /// an accepted connection does not exist anymore
    Closed {
        addr: SocketAddr,
    },
}

pub(crate) struct LanMouseListener {
    listen_rx: Receiver<ListenEvent>,
    listen_tx: Sender<ListenEvent>,
    listen_task: JoinHandle<()>,
    conns: Rc<AsyncMutex<Vec<(SocketAddr, ArcConn)>>>,
    request_port_change: Sender<u16>,
    port_changed: Receiver<Result<u16, ListenerCreationError>>,
}

pub(crate) type VerifyPeerCertificateFn = Arc<
    dyn (Fn(&[Vec<u8>], &[CertificateDer<'static>]) -> Result<(), webrtc_dtls::Error>)
        + Send
        + Sync,
>;

pub(crate) fn server_config(cert: Certificate, verify_peer: VerifyPeerCertificateFn) -> Config {
    Config {
        certificates: vec![cert],
        extended_master_secret: ExtendedMasterSecretType::Require,
        client_auth: RequireAnyClientCert,
        verify_peer_certificate: Some(verify_peer),
        ..Default::default()
    }
}

pub(crate) type ArcListener = Arc<dyn Listener + Send + Sync>;

/// Listen for peers starting a handshake. The handshake itself is up to the
/// caller: `webrtc_dtls::listener` does one after the other, so that a single
/// peer which went away in the middle of it blocks all others.
async fn listen(addr: SocketAddr) -> Result<ArcListener, Error> {
    let mut config = ListenConfig {
        accept_filter: Some(Box::new(|packet| {
            let is_handshake = packet.first() == Some(&HANDSHAKE_RECORD);
            Box::pin(async move { is_handshake })
        })),
        ..Default::default()
    };
    Ok(Arc::new(config.listen(addr).await?))
}

enum Handshake {
    Done {
        conn: ArcConn,
        addr: SocketAddr,
        fingerprint: String,
    },
    Rejected {
        fingerprint: String,
    },
    Failed,
}

async fn handshake(
    conn: ArcConn,
    addr: SocketAddr,
    cert: Certificate,
    authorized_keys: AuthorizedKeys,
) -> Handshake {
    let seen = Arc::new(OnceLock::new());
    let verify = {
        let seen = seen.clone();
        Arc::new(move |certs: &[Vec<u8>], _: &[CertificateDer<'static>]| {
            verify_peer(certs, &authorized_keys, &seen)
        })
    };
    let handshake = DTLSConn::new(conn, server_config(cert, verify), false, None);
    let result = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake).await;
    match (result, seen.get().cloned()) {
        (Ok(Ok(conn)), Some(fingerprint)) => Handshake::Done {
            conn: Arc::new(conn),
            addr,
            fingerprint,
        },
        (Ok(Err(webrtc_dtls::Error::ErrVerifyDataMismatch)), Some(fingerprint)) => {
            Handshake::Rejected { fingerprint }
        }
        (Ok(Ok(_)), None) => {
            log::warn!("{addr} connected without a certificate");
            Handshake::Failed
        }
        (Ok(Err(e)), _) => {
            log::warn!("accept: {addr}: {e}");
            Handshake::Failed
        }
        (Err(_), _) => {
            log::debug!("accept: {addr} did not finish its handshake");
            Handshake::Failed
        }
    }
}

impl LanMouseListener {
    pub(crate) async fn new(
        port: u16,
        cert: Certificate,
        authorized_keys: AuthorizedKeys,
    ) -> Result<Self, ListenerCreationError> {
        let listener = listen(any_address(port)).await?;
        Ok(Self::with_listener(listener, cert, authorized_keys))
    }

    pub(crate) fn with_listener(
        mut listener: ArcListener,
        cert: Certificate,
        authorized_keys: AuthorizedKeys,
    ) -> Self {
        let (listen_tx, listen_rx) = channel();
        let (request_port_change, mut request_port_change_rx) = channel();
        let (port_changed_tx, port_changed) = channel();

        let conns: Rc<AsyncMutex<Vec<(SocketAddr, ArcConn)>>> =
            Rc::new(AsyncMutex::new(Vec::new()));

        let conns_clone = conns.clone();
        let listen_task: JoinHandle<()> = {
            let listen_tx = listen_tx.clone();
            spawn_local(async move {
                let mut handshakes = JoinSet::new();
                loop {
                    tokio::select! {
                        c = listener.accept(), if handshakes.len() < MAX_HANDSHAKES => match c {
                            Ok((conn, addr)) => {
                                handshakes.spawn_local(handshake(
                                    conn,
                                    addr,
                                    cert.clone(),
                                    authorized_keys.clone(),
                                ));
                            }
                            Err(e) => {
                                log::warn!("accept: {e:?}");
                                // do not spin if this is permanent
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        },
                        Some(result) = handshakes.join_next() => match result {
                            Ok(Handshake::Done { conn, addr, fingerprint }) => {
                                log::info!("dtls client connected, ip: {addr}");
                                conns_clone.lock().await.push((addr, conn.clone()));
                                listen_tx.send(ListenEvent::Accept { addr, fingerprint }).expect("channel closed");
                                spawn_local(read_loop(conns_clone.clone(), addr, conn, listen_tx.clone()));
                            }
                            Ok(Handshake::Rejected { fingerprint }) => {
                                listen_tx.send(ListenEvent::Rejected { fingerprint }).expect("channel closed");
                            }
                            Ok(Handshake::Failed) => {}
                            Err(e) => log::warn!("accept: {e}"),
                        },
                        port = request_port_change_rx.recv() => {
                            let port = port.expect("channel closed");
                            match listen(any_address(port)).await {
                                Ok(new_listener) => {
                                    let _ = listener.close().await;
                                    listener = new_listener;
                                    port_changed_tx.send(Ok(port)).expect("channel closed");
                                }
                                Err(e) => {
                                    log::warn!("unable to change port: {e}");
                                    port_changed_tx.send(Err(e.into())).expect("channel closed");
                                }
                            };
                        },
                    };
                }
            })
        };

        Self {
            conns,
            listen_rx,
            listen_tx,
            listen_task,
            port_changed,
            request_port_change,
        }
    }

    pub(crate) fn request_port_change(&mut self, port: u16) {
        self.request_port_change.send(port).expect("channel closed");
    }

    pub(crate) async fn port_changed(&mut self) -> Result<u16, ListenerCreationError> {
        self.port_changed.recv().await.expect("channel closed")
    }

    pub(crate) async fn terminate(&mut self) {
        self.listen_task.abort();
        let conns = self.conns.lock().await;
        for (_, conn) in conns.iter() {
            let _ = conn.close().await;
        }
        self.listen_tx.close();
    }

    pub(crate) async fn reply(&self, addr: SocketAddr, message: impl Into<Message>) {
        let message = message.into();
        log::trace!("reply {message:?} >=>=>=>=>=> {addr}");
        let encoded = message.encode();
        let conns = self.conns.lock().await;
        for (a, conn) in conns.iter() {
            if *a == addr {
                let _ = conn.send(encoded.as_ref()).await;
            }
        }
    }
}

fn any_address(port: u16) -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], port))
}

impl Stream for LanMouseListener {
    type Item = ListenEvent;

    fn poll_next(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        self.listen_rx.poll_next_unpin(cx)
    }
}

async fn read_loop(
    conns: Rc<AsyncMutex<Vec<(SocketAddr, ArcConn)>>>,
    addr: SocketAddr,
    conn: ArcConn,
    dtls_tx: Sender<ListenEvent>,
) -> Result<(), Error> {
    let mut b = [0u8; MAX_MESSAGE_SIZE];

    while let Ok(len) = conn.recv(&mut b).await {
        let received = latency::start();
        match Message::decode(&b[..len]) {
            Ok(message) => dtls_tx
                .send(ListenEvent::Msg {
                    message,
                    addr,
                    received,
                })
                .expect("channel closed"),
            Err(e) => {
                // Skip the malformed/unknown datagram and keep
                // listening. Each DTLS recv returns one full
                // datagram, so a parse error here can't desync a
                // stream; the next call gets a fresh, framed
                // message. This makes the protocol forward-
                // compatible: a peer running a newer Lan Mouse
                // version can introduce additional event types
                // and old peers will simply ignore them rather
                // than dropping the connection.
                log::debug!("ignoring undecodable event from {addr}: {e}");
            }
        }
    }
    log::info!("dtls client disconnected {addr:?}");
    let mut conns = conns.lock().await;
    let index = conns
        .iter()
        .position(|(a, _)| *a == addr)
        .expect("connection not found");
    conns.remove(index);
    // fails if we are terminating
    let _ = dtls_tx.send(ListenEvent::Closed { addr });
    Ok(())
}

#[cfg(test)]
impl LanMouseListener {
    /// Only replies on `conns`.
    pub(crate) fn without_network(conns: Vec<(SocketAddr, ArcConn)>) -> Self {
        let (listen_tx, listen_rx) = channel();
        let (request_port_change, _) = channel();
        let (_, port_changed) = channel();
        Self {
            listen_rx,
            listen_tx,
            listen_task: spawn_local(async {}),
            conns: Rc::new(AsyncMutex::new(conns)),
            request_port_change,
            port_changed,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{
        client::ClientManager,
        config::ConfigClient,
        connect::{LanMouseConnection, LanMouseConnectionError, connect},
        crypto,
    };
    use futures::FutureExt;
    use lan_mouse_ipc::ClientHandle;
    use lan_mouse_proto::ProtoEvent;
    use std::collections::HashSet;
    use tokio::{
        net::UdpSocket,
        task::{LocalSet, unconstrained},
        time::timeout,
    };

    pub(crate) fn certificate() -> Certificate {
        Certificate::generate_self_signed(vec!["ignored".to_owned()]).expect("certificate")
    }

    pub(crate) fn authorize(cert: &Certificate) -> AuthorizedKeys {
        let keys = AuthorizedKeys::default();
        let fingerprint = crypto::certificate_fingerprint(cert);
        keys.write().unwrap().insert(fingerprint, "peer".to_owned());
        keys
    }

    /// everything which has arrived at one end of a pipe
    pub(crate) fn received(conn: &ArcConn) -> Vec<Message> {
        let mut buf = [0u8; MAX_MESSAGE_SIZE];
        let mut messages = vec![];
        // otherwise tokio may claim that there is nothing, to let others run
        while let Some(Ok(len)) = unconstrained(conn.recv(&mut buf)).now_or_never() {
            messages.push(Message::decode(&buf[..len]).expect("valid"));
        }
        messages
    }

    pub(crate) async fn loopback() -> (ArcListener, SocketAddr) {
        let listener = listen(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .expect("listen");
        let addr = listener.addr().await.expect("addr");
        (listener, addr)
    }

    /// The next connection. Nothing reads from it.
    pub(crate) async fn accept(
        listener: &ArcListener,
        cert: Certificate,
        authorized_keys: AuthorizedKeys,
    ) -> ArcConn {
        let (conn, addr) = listener.accept().await.expect("accept");
        match handshake(conn, addr, cert, authorized_keys).await {
            Handshake::Done { conn, .. } => conn,
            _ => panic!("handshake failed"),
        }
    }

    /// This is what a peer finds when it continues after it was frozen: the
    /// beginning of handshakes whose other end gave up long ago.
    #[tokio::test]
    async fn abandoned_handshakes_do_not_delay_others() {
        LocalSet::new()
            .run_until(async {
                let (client, server) = (certificate(), certificate());
                let (listener, addr) = loopback().await;
                let mut listener =
                    LanMouseListener::with_listener(listener, server.clone(), authorize(&client));

                let mut abandoned = vec![];
                for _ in 0..5 {
                    let socket = UdpSocket::bind("127.0.0.1:0").await.expect("bind");
                    // a handshake record without content
                    let mut record = vec![HANDSHAKE_RECORD, 0xfe, 0xfd];
                    record.extend([0; 10]);
                    socket.send_to(&record, addr).await.expect("send");
                    abandoned.push(socket);
                }

                let start = Instant::now();
                let connected = connect(addr, client.clone(), authorize(&server)).await;
                assert!(connected.is_ok());
                assert!(start.elapsed() < Duration::from_secs(2));
                let event = timeout(Duration::from_secs(1), listener.next()).await;
                let Ok(Some(ListenEvent::Accept { fingerprint, .. })) = event else {
                    panic!("connection was not reported");
                };
                assert_eq!(fingerprint, crypto::certificate_fingerprint(&client));
                listener.terminate().await;
            })
            .await;
    }

    async fn wait_until_alive(connection: &LanMouseConnection, handle: ClientHandle) {
        let alive = async {
            while !connection.link(handle).alive {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(Duration::from_secs(3), alive)
            .await
            .expect("peer must answer");
    }

    #[tokio::test]
    async fn closed_connection_can_be_replaced() {
        LocalSet::new()
            .run_until(async {
                let (client, server) = (certificate(), certificate());
                let (listener, addr) = loopback().await;
                let mut listener =
                    LanMouseListener::with_listener(listener, server.clone(), authorize(&client));
                spawn_local(async move {
                    while let Some(event) = listener.next().await {
                        if let ListenEvent::Msg {
                            message: Message::Event(ProtoEvent::Ping),
                            addr,
                            ..
                        } = event
                        {
                            listener.reply(addr, ProtoEvent::Pong(true)).await;
                        }
                    }
                });

                let clients = ClientManager::default();
                let handle = clients.add_with_config(ConfigClient {
                    ips: HashSet::from([addr.ip()]),
                    hostname: None,
                    port: addr.port(),
                    pos: lan_mouse_ipc::Position::Left,
                    active: true,
                    enter_hook: None,
                    leave_hook: None,
                    place: None,
                    displays: vec![],
                    room: None,
                });
                let (rejected_tx, _rejected_rx) = channel();
                let connection =
                    LanMouseConnection::new(client, clients, authorize(&server), rejected_tx);
                let enter = ProtoEvent::Enter(lan_mouse_proto::Position::Right);

                // sending does not connect
                assert!(connection.send(enter, handle).await.is_err());
                assert!(!connection.link(handle).connecting);

                assert!(connection.connect(handle));
                assert!(connection.link(handle).connecting);
                wait_until_alive(&connection, handle).await;
                assert!(connection.send(enter, handle).await.is_ok());

                connection.close(handle);
                let link = connection.link(handle);
                assert!(link.connected_since.is_none() && !link.alive);
                assert!(connection.send(enter, handle).await.is_err());

                // the end of the old connection does not affect the new one
                assert!(connection.connect(handle));
                wait_until_alive(&connection, handle).await;
                tokio::time::sleep(Duration::from_millis(200)).await;
                assert!(connection.link(handle).alive);

                // an attempt which was given up does not leave a connection
                connection.forget(handle);
                assert!(connection.connect(handle));
                connection.forget(handle);
                tokio::time::sleep(Duration::from_millis(500)).await;
                assert!(connection.link(handle).connected_since.is_none());
            })
            .await;
    }

    #[tokio::test]
    async fn both_ends_learn_about_a_rejected_client() {
        LocalSet::new()
            .run_until(async {
                let (client, server) = (certificate(), certificate());
                let (listener, addr) = loopback().await;
                let mut listener = LanMouseListener::with_listener(
                    listener,
                    server.clone(),
                    AuthorizedKeys::default(),
                );
                let result = connect(addr, client.clone(), authorize(&server)).await;
                assert!(matches!(result, Err((_, LanMouseConnectionError::Refused))));
                let event = timeout(Duration::from_secs(1), listener.next()).await;
                let Ok(Some(ListenEvent::Rejected { fingerprint })) = event else {
                    panic!("rejection was not reported");
                };
                assert_eq!(fingerprint, crypto::certificate_fingerprint(&client));
                listener.terminate().await;
            })
            .await;
    }
}
