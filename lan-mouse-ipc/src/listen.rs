use futures::{
    Stream, StreamExt, future,
    stream::{self, BoxStream, SelectAll},
};
#[cfg(unix)]
use std::path::PathBuf;
use std::{
    io::ErrorKind,
    pin::Pin,
    task::{Context, Poll},
};

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, WriteHalf};
use tokio_stream::wrappers::LinesStream;

#[cfg(unix)]
use tokio::net::UnixListener;
#[cfg(unix)]
use tokio::net::UnixStream;

#[cfg(windows)]
use tokio::net::TcpListener;
#[cfg(windows)]
use tokio::net::TcpStream;

use crate::{FrontendEvent, FrontendRequest, IpcError, IpcListenerCreationError};

type ConnectionId = u64;

struct Connection {
    id: ConnectionId,
    #[cfg(unix)]
    tx: WriteHalf<UnixStream>,
    #[cfg(windows)]
    tx: WriteHalf<TcpStream>,
    /// asked for these events with [`FrontendRequest::WatchControl`]
    watches_control: bool,
}

/// Whether frontends only understand this if they sent
/// [`FrontendRequest::WatchControl`]. Others exit when they receive it.
fn needs_watch_control(event: &FrontendEvent) -> bool {
    matches!(
        event,
        FrontendEvent::ActiveClient(_) | FrontendEvent::ReleaseBind(_) | FrontendEvent::Displays(_)
    )
}

pub struct AsyncFrontendListener {
    #[cfg(windows)]
    listener: TcpListener,
    #[cfg(unix)]
    listener: UnixListener,
    #[cfg(unix)]
    socket_path: PathBuf,
    /// lines received per connection, `None` once it is closed or failed
    line_streams: SelectAll<BoxStream<'static, (ConnectionId, Option<String>)>>,
    connections: Vec<Connection>,
    next_id: ConnectionId,
}

impl AsyncFrontendListener {
    pub async fn new() -> Result<Self, IpcListenerCreationError> {
        #[cfg(unix)]
        let (socket_path, listener) = {
            let socket_path = crate::default_socket_path()?;

            log::debug!("remove socket: {socket_path:?}");
            if socket_path.exists() {
                // try to connect to see if some other instance
                // of lan-mouse is already running
                match UnixStream::connect(&socket_path).await {
                    // connected -> lan-mouse is already running
                    Ok(_) => return Err(IpcListenerCreationError::AlreadyRunning),
                    // lan-mouse is not running but a socket was left behind
                    Err(e) => {
                        log::debug!("{socket_path:?}: {e} - removing left behind socket");
                        let _ = std::fs::remove_file(&socket_path);
                    }
                }
            }
            let listener = match UnixListener::bind(&socket_path) {
                Ok(ls) => ls,
                // some other lan-mouse instance has bound the socket in the meantime
                Err(e) if e.kind() == ErrorKind::AddrInUse => {
                    return Err(IpcListenerCreationError::AlreadyRunning);
                }
                Err(e) => return Err(IpcListenerCreationError::Bind(e)),
            };
            (socket_path, listener)
        };

        #[cfg(windows)]
        let listener = match TcpListener::bind("127.0.0.1:5252").await {
            Ok(ls) => ls,
            // some other lan-mouse instance has bound the socket in the meantime
            Err(e) if e.kind() == ErrorKind::AddrInUse => {
                return Err(IpcListenerCreationError::AlreadyRunning);
            }
            Err(e) => return Err(IpcListenerCreationError::Bind(e)),
        };

        let adapter = Self {
            listener,
            #[cfg(unix)]
            socket_path,
            line_streams: SelectAll::new(),
            connections: vec![],
            next_id: 0,
        };

        Ok(adapter)
    }

    /// send an event to all frontends that understand it
    pub async fn broadcast(&mut self, notify: FrontendEvent) {
        let only_watching = needs_watch_control(&notify);
        // encode event
        let mut json = serde_json::to_string(&notify).unwrap();
        json.push('\n');

        let mut keep = vec![];
        // TODO do simultaneously
        for connection in self.connections.iter_mut() {
            if only_watching && !connection.watches_control {
                keep.push(true);
                continue;
            }
            // write len + payload
            if connection.tx.write(json.as_bytes()).await.is_err() {
                keep.push(false);
                continue;
            }
            keep.push(true);
        }

        // could not find a better solution because async
        let mut keep = keep.into_iter();
        self.connections.retain(|_| keep.next().unwrap());
    }
}

#[cfg(unix)]
impl Drop for AsyncFrontendListener {
    fn drop(&mut self) {
        log::debug!("remove socket: {:?}", self.socket_path);
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

impl Stream for AsyncFrontendListener {
    type Item = Result<FrontendRequest, IpcError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        // Has to be polled until it is pending (or empty), otherwise we are not
        // woken up for further requests.
        while let Poll::Ready(Some((id, line))) = self.line_streams.poll_next_unpin(cx) {
            match line {
                Some(l) => {
                    let request = serde_json::from_str(l.as_str()).map_err(|e| e.into());
                    if matches!(request, Ok(FrontendRequest::WatchControl)) {
                        for connection in self.connections.iter_mut().filter(|c| c.id == id) {
                            connection.watches_control = true;
                        }
                    }
                    return Poll::Ready(Some(request));
                }
                // drops the connection, which tells the frontend that we read everything
                None => self.connections.retain(|connection| connection.id != id),
            }
        }
        let mut sync = false;
        while let Poll::Ready(Ok((stream, _))) = self.listener.poll_accept(cx) {
            let (rx, tx) = tokio::io::split(stream);
            let buf_reader = BufReader::new(rx);
            let lines = buf_reader.lines();
            let id = self.next_id;
            self.next_id += 1;
            // A connection that failed keeps returning errors: stop at the first.
            let lines = LinesStream::new(lines)
                .map(Result::ok)
                .take_while(|line| future::ready(line.is_some()))
                .chain(stream::once(future::ready(None)))
                .map(move |line| (id, line));
            self.line_streams.push(lines.boxed());
            self.connections.push(Connection {
                id,
                tx,
                watches_control: false,
            });
            sync = true;
        }
        if sync {
            Poll::Ready(Some(Ok(FrontendRequest::Sync)))
        } else {
            Poll::Pending
        }
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::connect_async::{finish, split};
    use std::time::Duration;
    use tokio::{io::AsyncReadExt, time::timeout};

    async fn listener() -> (AsyncFrontendListener, std::net::SocketAddr) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let listener = AsyncFrontendListener {
            listener,
            line_streams: SelectAll::new(),
            connections: vec![],
            next_id: 0,
        };
        (listener, addr)
    }

    async fn next(listener: &mut AsyncFrontendListener) -> FrontendRequest {
        timeout(Duration::from_secs(2), listener.next())
            .await
            .expect("request not received")
            .unwrap()
            .unwrap()
    }

    #[tokio::test]
    async fn reset_connection_does_not_block_others() {
        let (mut listener, addr) = listener().await;
        let mut gui = TcpStream::connect(addr).await.unwrap();
        assert_eq!(next(&mut listener).await, FrontendRequest::Sync);

        // closing a connection with unread data resets it
        for _ in 0..2 {
            let mut other = TcpStream::connect(addr).await.unwrap();
            assert_eq!(next(&mut listener).await, FrontendRequest::Sync);
            listener.broadcast(FrontendEvent::Deleted(0)).await;
            other.read_exact(&mut [0; 1]).await.unwrap();
            other.write_all(b"\"SaveConfiguration\"\n").await.unwrap();
            drop(other);
            // this request may or may not be received
            let _ = timeout(Duration::from_millis(100), listener.next()).await;
        }

        // a separate task, so that only the requests themselves wake up the listener
        tokio::spawn(async move {
            for _ in 0..3 {
                tokio::time::sleep(Duration::from_millis(100)).await;
                gui.write_all(b"\"Create\"\n").await.unwrap();
            }
            future::pending::<()>().await;
        });
        for _ in 0..3 {
            assert_eq!(next(&mut listener).await, FrontendRequest::Create);
        }
        assert_eq!(listener.connections.len(), 1);
    }

    #[tokio::test]
    async fn finished_requests_are_received() {
        let (mut listener, addr) = listener().await;
        for _ in 0..20 {
            let request = async {
                let (rx, mut tx) = split(TcpStream::connect(addr).await.unwrap());
                tx.request(FrontendRequest::Create).await.unwrap();
                finish(rx, tx).await.unwrap();
            };
            let receive = async {
                assert_eq!(next(&mut listener).await, FrontendRequest::Sync);
                listener.broadcast(FrontendEvent::Deleted(0)).await;
                assert_eq!(next(&mut listener).await, FrontendRequest::Create);
                // process the end of the connection
                let _ = timeout(Duration::from_millis(50), listener.next()).await;
            };
            tokio::join!(request, receive);
        }
        assert!(listener.connections.is_empty());
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::timeout;

    async fn next(listener: &mut AsyncFrontendListener) -> FrontendRequest {
        timeout(Duration::from_secs(2), listener.next())
            .await
            .expect("request not received")
            .unwrap()
            .unwrap()
    }

    async fn next_event(frontend: &mut BufReader<UnixStream>) -> FrontendEvent {
        let mut line = String::new();
        timeout(Duration::from_secs(2), frontend.read_line(&mut line))
            .await
            .expect("event not received")
            .unwrap();
        serde_json::from_str(&line).unwrap()
    }

    #[tokio::test]
    async fn only_frontends_that_asked_are_told_who_has_the_input() {
        let name = format!("lan-mouse-test-{}.sock", std::process::id());
        let socket_path = std::env::temp_dir().join(name);
        let _ = std::fs::remove_file(&socket_path);
        let mut listener = AsyncFrontendListener {
            listener: UnixListener::bind(&socket_path).unwrap(),
            socket_path: socket_path.clone(),
            line_streams: SelectAll::new(),
            connections: vec![],
            next_id: 0,
        };
        let connect = async || BufReader::new(UnixStream::connect(&socket_path).await.unwrap());
        let watch = b"\"WatchControl\"\n";

        let mut new = connect().await;
        assert_eq!(next(&mut listener).await, FrontendRequest::Sync);
        new.get_mut().write_all(watch).await.unwrap();
        assert_eq!(next(&mut listener).await, FrontendRequest::WatchControl);
        let mut old = connect().await;
        assert_eq!(next(&mut listener).await, FrontendRequest::Sync);

        listener
            .broadcast(FrontendEvent::ActiveClient(Some(1)))
            .await;
        listener
            .broadcast(FrontendEvent::ReleaseBind(vec![1, 2]))
            .await;
        listener.broadcast(FrontendEvent::Deleted(3)).await;
        assert!(matches!(
            next_event(&mut old).await,
            FrontendEvent::Deleted(3)
        ));
        assert!(matches!(
            next_event(&mut new).await,
            FrontendEvent::ActiveClient(Some(1))
        ));
        assert!(matches!(
            next_event(&mut new).await,
            FrontendEvent::ReleaseBind(keys) if keys == [1, 2]
        ));
        assert!(matches!(
            next_event(&mut new).await,
            FrontendEvent::Deleted(3)
        ));
    }
}
