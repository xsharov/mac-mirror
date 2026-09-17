use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, TryRecvError, bounded};

use super::ClipboardGeneration;

const POLL_INTERVAL: Duration = Duration::from_millis(200);

pub(super) struct ClipboardPollSnapshot {
    pub generation: ClipboardGeneration,
    pub paths: Vec<PathBuf>,
}

type PollResult = Result<Option<ClipboardPollSnapshot>, String>;

pub(super) struct ClipboardPoll {
    request_tx: Sender<(u64, Option<ClipboardGeneration>)>,
    result_rx: Receiver<(u64, PollResult)>,
    epoch: u64,
    in_flight: bool,
    last_poll: Instant,
}

impl ClipboardPoll {
    pub fn start(
        mut read: impl FnMut(Option<ClipboardGeneration>) -> PollResult + Send + 'static,
    ) -> Result<Self, String> {
        let (request_tx, request_rx) = bounded(1);
        let (result_tx, result_rx) = bounded(1);
        thread::Builder::new()
            .name("mac-mirror-file-clipboard".to_owned())
            .spawn(move || {
                while let Ok((epoch, generation)) = request_rx.recv() {
                    if result_tx.send((epoch, read(generation))).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| format!("could not start file clipboard worker: {error}"))?;
        Ok(Self {
            request_tx,
            result_rx,
            epoch: 0,
            in_flight: false,
            last_poll: Instant::now() - POLL_INTERVAL,
        })
    }

    pub fn request_scan(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        self.last_poll = Instant::now() - POLL_INTERVAL;
    }

    pub fn poll(&mut self, last_generation: Option<ClipboardGeneration>) -> PollResult {
        self.poll_at(last_generation, Instant::now())
    }

    fn poll_at(
        &mut self,
        last_generation: Option<ClipboardGeneration>,
        now: Instant,
    ) -> PollResult {
        if self.in_flight {
            match self.result_rx.try_recv() {
                Ok((epoch, result)) => {
                    self.in_flight = false;
                    if epoch == self.epoch {
                        return result;
                    }
                }
                Err(TryRecvError::Empty) => return Ok(None),
                Err(TryRecvError::Disconnected) => {
                    return Err("file clipboard worker stopped".to_owned());
                }
            }
        }
        if now.saturating_duration_since(self.last_poll) >= POLL_INTERVAL {
            self.request_tx
                .try_send((self.epoch, last_generation))
                .map_err(|error| format!("could not request file clipboard scan: {error}"))?;
            self.in_flight = true;
            self.last_poll = now;
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_pasteboard_read_does_not_block_polling_or_queue_more_reads() {
        let (started_tx, started_rx) = bounded(1);
        let (release_tx, release_rx) = bounded(1);
        let mut poller = ClipboardPoll::start(move |_| {
            started_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            Ok(None)
        })
        .unwrap();
        assert!(poller.poll(None).unwrap().is_none());
        started_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        for _ in 0..100 {
            assert!(
                poller
                    .poll_at(None, Instant::now() + Duration::from_secs(1))
                    .unwrap()
                    .is_none()
            );
        }
        assert!(poller.request_tx.is_empty());
        release_tx.send(()).unwrap();
    }

    #[test]
    fn clipboard_replacement_invalidates_an_in_flight_snapshot() {
        let (release_tx, release_rx) = bounded(1);
        let mut poller = ClipboardPoll::start(move |_| {
            release_rx.recv().unwrap();
            Ok(Some(ClipboardPollSnapshot {
                generation: ClipboardGeneration::new(1),
                paths: vec![PathBuf::from("old.txt")],
            }))
        })
        .unwrap();
        assert!(poller.poll(None).unwrap().is_none());
        poller.request_scan();
        release_tx.send(()).unwrap();
        let result = poller
            .result_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        let snapshot = result.1.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(snapshot.generation, ClipboardGeneration::new(1));
        assert_eq!(snapshot.paths, vec![PathBuf::from("old.txt")]);
        let (result_tx, result_rx) = bounded(1);
        result_tx.send(result).unwrap();
        poller.result_rx = result_rx;
        poller.last_poll = Instant::now();
        assert!(
            poller
                .poll(Some(ClipboardGeneration::new(2)))
                .unwrap()
                .is_none()
        );
        assert!(!poller.in_flight);
    }
}
