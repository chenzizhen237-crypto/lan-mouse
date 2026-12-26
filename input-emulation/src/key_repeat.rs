//! Repeats the key which was pressed last while it is held.
//!
//! Whoever releases a key does not wait for the task which repeats it, nor rely
//! on it having run at all: a key may be pressed and released, or everything
//! terminated, before the task is polled for the first time.

use std::time::Duration;

use tokio::task::{JoinHandle, spawn_local};

const DELAY: Duration = Duration::from_millis(500);
const INTERVAL: Duration = Duration::from_millis(32);

/// posts the events
pub(crate) trait Keyboard: Clone + 'static {
    fn post(&self, key: u16, pressed: bool);
}

pub(crate) struct KeyRepeat<K: Keyboard> {
    keyboard: K,
    /// the key which is down, and the task repeating it
    held: Option<(u16, JoinHandle<()>)>,
}

impl<K: Keyboard> KeyRepeat<K> {
    pub(crate) fn new(keyboard: K) -> Self {
        Self {
            keyboard,
            held: None,
        }
    }

    /// Press `key` and repeat it until it is released. There can only be one
    /// repeating key, and it is always the last one to be pressed.
    pub(crate) fn press(&mut self, key: u16) {
        self.release();
        self.keyboard.post(key, true);
        let keyboard = self.keyboard.clone();
        let task = spawn_local(async move {
            tokio::time::sleep(DELAY).await;
            loop {
                keyboard.post(key, true);
                tokio::time::sleep(INTERVAL).await;
            }
        });
        self.held = Some((key, task));
    }

    /// Release the key which is down, if there is one.
    pub(crate) fn release(&mut self) {
        if let Some((key, task)) = self.held.take() {
            // It runs on this thread, so it is not posting anything right now,
            // and it is never polled again, even if it was not polled before.
            task.abort();
            self.keyboard.post(key, false);
        }
    }
}

/// The task must not go on without anybody who could stop it.
impl<K: Keyboard> Drop for KeyRepeat<K> {
    fn drop(&mut self) {
        self.release();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Emulation, EmulationError, EmulationHandle, InputEmulation};
    use async_trait::async_trait;
    use input_event::{Event, KeyboardEvent};
    use std::{
        collections::{HashMap, HashSet},
        future::Future,
        sync::{Arc, Mutex},
    };
    use tokio::{
        task::LocalSet,
        time::{sleep, timeout},
    };

    const A: u16 = 30;
    const B: u16 = 48;
    const MS: Duration = Duration::from_millis(1);

    #[derive(Clone, Default)]
    struct Recorder(Arc<Mutex<Vec<(u16, bool)>>>);

    impl Keyboard for Recorder {
        fn post(&self, key: u16, pressed: bool) {
            self.0.lock().unwrap().push((key, pressed));
        }
    }

    impl Recorder {
        fn take(&self) -> Vec<(u16, bool)> {
            std::mem::take(&mut self.0.lock().unwrap())
        }
    }

    /// handles keys like the macOS backend
    struct Backend(KeyRepeat<Recorder>);

    #[async_trait]
    impl Emulation for Backend {
        async fn consume(
            &mut self,
            event: Event,
            _: EmulationHandle,
        ) -> Result<(), EmulationError> {
            match event {
                Event::Keyboard(KeyboardEvent::Key { key, state: 1, .. }) => {
                    self.0.press(key as u16)
                }
                Event::Keyboard(KeyboardEvent::Key { .. }) => self.0.release(),
                _ => {}
            }
            Ok(())
        }
        async fn create(&mut self, _: EmulationHandle) {}
        async fn destroy(&mut self, _: EmulationHandle) {}
        async fn terminate(&mut self) {
            self.0.release();
        }
    }

    fn emulation() -> (InputEmulation, Recorder) {
        let keyboard = Recorder::default();
        let emulation = InputEmulation {
            emulation: Box::new(Backend(KeyRepeat::new(keyboard.clone()))),
            handles: HashSet::new(),
            pressed: HashMap::new(),
        };
        (emulation, keyboard)
    }

    fn key(key: u16, state: u8) -> Event {
        Event::Keyboard(KeyboardEvent::Key {
            time: 0,
            key: key.into(),
            state,
        })
    }

    /// Everything in `test` until its first sleep happens without a yield, so no
    /// repeat task has been polled by then. The time limit is what fails if
    /// something waits for such a task.
    async fn run(test: impl Future<Output = ()>) {
        LocalSet::new()
            .run_until(timeout(60_000 * MS, test))
            .await
            .expect("blocked");
    }

    #[tokio::test(start_paused = true)]
    async fn released_before_the_task_has_run() {
        run(async {
            let (mut emulation, keyboard) = emulation();
            emulation.create(0).await;
            emulation.consume(key(A, 1), 0).await.unwrap();
            emulation.consume(key(A, 0), 0).await.unwrap();
            assert_eq!(keyboard.take(), [(A, true), (A, false)]);
            sleep(5_000 * MS).await;
            assert_eq!(keyboard.take(), []);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn replaced_before_the_task_has_run() {
        run(async {
            let (mut emulation, keyboard) = emulation();
            emulation.create(0).await;
            emulation.consume(key(A, 1), 0).await.unwrap();
            emulation.consume(key(B, 1), 0).await.unwrap();
            assert_eq!(keyboard.take(), [(A, true), (A, false), (B, true)]);
            // the end of the first task does not affect the second one, which
            // repeats after 500 and 532ms
            sleep(550 * MS).await;
            assert_eq!(keyboard.take(), [(B, true); 2]);
            emulation.consume(key(B, 0), 0).await.unwrap();
            assert_eq!(keyboard.take(), [(B, false)]);
            sleep(5_000 * MS).await;
            assert_eq!(keyboard.take(), []);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn peer_leaves_before_the_task_has_run() {
        run(async {
            let (mut emulation, keyboard) = emulation();
            emulation.create(0).await;
            emulation.consume(key(A, 1), 0).await.unwrap();
            emulation.destroy(0).await;
            assert_eq!(keyboard.take(), [(A, true), (A, false)]);
            sleep(5_000 * MS).await;
            assert_eq!(keyboard.take(), []);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn terminated_before_the_task_has_run() {
        run(async {
            let (mut emulation, keyboard) = emulation();
            emulation.create(0).await;
            emulation.consume(key(A, 1), 0).await.unwrap();
            emulation.terminate().await;
            drop(emulation);
            assert_eq!(keyboard.take(), [(A, true), (A, false)]);
            sleep(5_000 * MS).await;
            assert_eq!(keyboard.take(), []);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn dropped_without_being_terminated() {
        run(async {
            let (mut emulation, keyboard) = emulation();
            emulation.create(0).await;
            emulation.consume(key(A, 1), 0).await.unwrap();
            sleep(10 * MS).await;
            drop(emulation);
            assert_eq!(keyboard.take(), [(A, true), (A, false)]);
            sleep(5_000 * MS).await;
            assert_eq!(keyboard.take(), []);
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn held_key_repeats_until_it_is_released() {
        run(async {
            let keyboard = Recorder::default();
            let mut repeat = KeyRepeat::new(keyboard.clone());
            repeat.press(A);
            sleep(490 * MS).await;
            assert_eq!(keyboard.take(), [(A, true)]);
            // at 500, 532, 564 and 596ms
            sleep(120 * MS).await;
            assert_eq!(keyboard.take(), [(A, true); 4]);
            repeat.release();
            repeat.release();
            sleep(5_000 * MS).await;
            assert_eq!(keyboard.take(), [(A, false)]);
        })
        .await;
    }
}
