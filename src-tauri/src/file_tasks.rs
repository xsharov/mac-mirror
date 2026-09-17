use std::future::Future;
use std::sync::OnceLock;

use tokio::runtime::{Builder, Runtime};

static RUNTIME: OnceLock<Result<Runtime, String>> = OnceLock::new();

pub(crate) fn spawn(task: impl Future<Output = ()> + Send + 'static) -> Result<(), String> {
    let runtime = RUNTIME.get_or_init(|| {
        Builder::new_multi_thread()
            .worker_threads(2)
            .max_blocking_threads(4)
            .thread_name("mac-mirror-files")
            .enable_all()
            .build()
            .map_err(|error| format!("could not start file transfer workers: {error}"))
    });
    match runtime {
        Ok(runtime) => {
            runtime.spawn(task);
            Ok(())
        }
        Err(error) => Err(error.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;
    use tokio::sync::oneshot;

    #[tokio::test(flavor = "current_thread")]
    async fn blocked_file_work_does_not_block_input_runtime() {
        let input_thread = std::thread::current().id();
        let (started_tx, started_rx) = oneshot::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (finished_tx, mut finished_rx) = oneshot::channel();
        spawn(async move {
            let _ = started_tx.send(std::thread::current().id());
            let released = release_rx.recv_timeout(Duration::from_secs(2)).is_ok();
            let _ = finished_tx.send(released);
        })
        .unwrap();
        let worker_thread = tokio::time::timeout(Duration::from_secs(1), started_rx)
            .await
            .unwrap()
            .unwrap();
        assert_ne!(input_thread, worker_thread);
        tokio::time::timeout(
            Duration::from_millis(250),
            tokio::time::sleep(Duration::from_millis(20)),
        )
        .await
        .expect("input timer stalled behind file work");
        assert!(matches!(
            finished_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        release_tx.send(()).unwrap();
        assert!(finished_rx.await.unwrap());
    }
}
