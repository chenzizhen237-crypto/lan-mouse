//! The connection to the service. It lives in its own threads, so that the
//! interface never waits for the service.

use std::{io, sync::mpsc, thread, time::Duration};

use lan_mouse_ipc::{FrontendEvent, FrontendRequest, IpcError};

const RETRY_INTERVAL: Duration = Duration::from_millis(250);

/// Sends requests to one instance of the service. They are lost with it: a new
/// one numbers the devices anew, so they could hit the wrong device.
pub type Requests = mpsc::Sender<FrontendRequest>;

// there are never many of them
#[allow(clippy::large_enum_variant)]
#[derive(Debug)]
pub enum LinkEvent {
    Connected(Requests),
    Event(FrontendEvent),
    Lost,
}

/// Connects to the service again and again until the receiver is dropped.
pub fn start() -> async_channel::Receiver<LinkEvent> {
    start_with(RETRY_INTERVAL, || {
        let (mut reader, mut writer) = lan_mouse_ipc::try_connect().ok()?;
        Some((
            std::iter::from_fn(move || reader.next_event()),
            move |request| writer.request(request),
        ))
    })
}

fn start_with<C, R, W>(retry: Duration, mut connect: C) -> async_channel::Receiver<LinkEvent>
where
    C: FnMut() -> Option<(R, W)> + Send + 'static,
    R: Iterator<Item = Result<FrontendEvent, IpcError>>,
    W: FnMut(FrontendRequest) -> io::Result<()> + Send + 'static,
{
    // the service is not read any faster than the interface handles it
    let (tx, rx) = async_channel::bounded(64);
    thread::spawn(move || {
        while !tx.is_closed() {
            let Some((reader, mut writer)) = connect() else {
                thread::sleep(retry);
                continue;
            };
            let (requests, queue) = mpsc::channel();
            // ends when the interface drops its sender
            thread::spawn(move || {
                for request in queue {
                    if let Err(e) = writer(request) {
                        log::warn!("the service did not receive a request: {e}");
                        return;
                    }
                }
            });
            if tx.send_blocking(LinkEvent::Connected(requests)).is_err() {
                return;
            }
            for event in reader {
                let event = match event {
                    Ok(event) => event,
                    // sent by a newer version
                    Err(IpcError::Json(e)) => {
                        log::debug!("ignoring an unknown event: {e}");
                        continue;
                    }
                    Err(e) => {
                        log::warn!("lost the connection to the service: {e}");
                        break;
                    }
                };
                if tx.send_blocking(LinkEvent::Event(event)).is_err() {
                    return;
                }
            }
            if tx.send_blocking(LinkEvent::Lost).is_err() {
                return;
            }
            thread::sleep(retry);
        }
    });
    rx
}

#[cfg(test)]
mod tests {
    use super::*;

    type Events = std::vec::IntoIter<Result<FrontendEvent, IpcError>>;

    fn unknown() -> IpcError {
        serde_json::from_str::<FrontendEvent>("{\"New\":1}")
            .unwrap_err()
            .into()
    }

    #[test]
    fn reconnects_and_never_replays_requests() {
        let (seen_tx, seen) = mpsc::channel();
        let mut attempt = 0;
        let connect = move || {
            attempt += 1;
            let events: Events = match attempt {
                1 => return None,
                2 => vec![
                    Err(unknown()),
                    Ok(FrontendEvent::Deleted(1)),
                    Err(io::Error::from(io::ErrorKind::BrokenPipe).into()),
                    Ok(FrontendEvent::Deleted(2)),
                ],
                _ => vec![Ok(FrontendEvent::Deleted(3))],
            }
            .into_iter();
            let seen = seen_tx.clone();
            let write = move |request: FrontendRequest| {
                seen.send((attempt, request)).unwrap();
                Ok(())
            };
            Some((events, write))
        };
        let events = start_with(Duration::ZERO, connect);
        let next = || events.recv_blocking().unwrap();

        let LinkEvent::Connected(first) = next() else {
            panic!("not connected");
        };
        assert!(matches!(
            next(),
            LinkEvent::Event(FrontendEvent::Deleted(1))
        ));
        assert!(matches!(next(), LinkEvent::Lost));
        let LinkEvent::Connected(second) = next() else {
            panic!("not connected again");
        };
        second.send(FrontendRequest::Create).unwrap();
        assert_eq!(seen.recv().unwrap(), (3, FrontendRequest::Create));
        // still belongs to the first one
        first.send(FrontendRequest::Sync).unwrap();
        assert_eq!(seen.recv().unwrap(), (2, FrontendRequest::Sync));
        assert!(matches!(
            next(),
            LinkEvent::Event(FrontendEvent::Deleted(3))
        ));
    }
}
