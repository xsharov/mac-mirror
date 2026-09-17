use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use tempfile::tempdir;
use tokio::io::split;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

use super::*;

#[tokio::test]
async fn local_tcp_disconnect_resumes_large_stream_from_partial() {
    let source = tempdir().unwrap();
    let destination = tempdir().unwrap();
    let file = source.path().join("large.bin");
    let contents = (0..(MAX_CHUNK_SIZE * 12 + 137))
        .map(|index| (index % 251) as u8)
        .collect::<Vec<_>>();
    std::fs::write(&file, &contents).unwrap();
    let binding = TransferBinding::random(501);
    let prepared = Arc::new(
        prepare_transfer(
            binding.clone(),
            &[file],
            &CancellationToken::default(),
            &|_| {},
        )
        .await
        .unwrap(),
    );
    let listener = Arc::new(TcpListener::bind(("127.0.0.1", 0)).await.unwrap());
    let address = listener.local_addr().unwrap();
    let first_listener = listener.clone();
    let first_destination = destination.path().to_path_buf();
    let first_binding = binding.clone();
    let first_receiver = tokio::spawn(async move {
        let (stream, _) = first_listener.accept().await.unwrap();
        let (mut reader, mut writer) = split(stream);
        let (cut_tx, mut cut_rx) = mpsc::channel(1);
        let reporter = move |progress: TransferProgress| {
            if progress.stage == TransferStage::Transferring
                && progress.bytes_transferred >= (MAX_CHUNK_SIZE * 3) as u64
            {
                let _ = cut_tx.try_send(());
            }
        };
        let cancelled = CancellationToken::default();
        let interrupted = {
            let receive = receive_transfer(
                first_binding,
                &first_destination,
                &mut reader,
                &mut writer,
                &cancelled,
                &reporter,
            );
            tokio::pin!(receive);
            tokio::select! {
                result = &mut receive => panic!("transfer completed before interruption: {result:?}"),
                signal = cut_rx.recv() => signal.is_some(),
            }
        };
        drop(reader);
        drop(writer);
        interrupted
    });
    let first_stream = TcpStream::connect(address).await.unwrap();
    let (mut sender_reader, mut sender_writer) = split(first_stream);
    let first_sent = send_prepared(
        &prepared,
        &mut sender_reader,
        &mut sender_writer,
        &CancellationToken::default(),
        &|_| {},
    )
    .await;
    assert!(first_receiver.await.unwrap());
    assert!(first_sent.as_ref().is_err_and(TransferError::is_retryable));
    let partial = std::fs::read_dir(destination.path())
        .unwrap()
        .flatten()
        .find(|entry| entry.file_name().to_string_lossy().ends_with(".partial"))
        .unwrap();
    let partial_size = partial.metadata().unwrap().len();
    assert!(partial_size >= (MAX_CHUNK_SIZE * 3) as u64);
    assert!(partial_size < contents.len() as u64);

    let resumed_from = Arc::new(AtomicU64::new(0));
    let resumed_reporter_value = resumed_from.clone();
    let second_listener = listener.clone();
    let second_destination = destination.path().to_path_buf();
    let second_binding = binding.clone();
    let second_receiver = tokio::spawn(async move {
        let (stream, _) = second_listener.accept().await.unwrap();
        let (mut reader, mut writer) = split(stream);
        let reporter = move |progress: TransferProgress| {
            if progress.stage == TransferStage::Transferring && progress.bytes_transferred > 0 {
                let _ = resumed_reporter_value.compare_exchange(
                    0,
                    progress.bytes_transferred,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                );
            }
        };
        receive_transfer(
            second_binding,
            &second_destination,
            &mut reader,
            &mut writer,
            &CancellationToken::default(),
            &reporter,
        )
        .await
    });
    let second_stream = TcpStream::connect(address).await.unwrap();
    let (mut sender_reader, mut sender_writer) = split(second_stream);
    send_prepared(
        &prepared,
        &mut sender_reader,
        &mut sender_writer,
        &CancellationToken::default(),
        &|_| {},
    )
    .await
    .unwrap();
    second_receiver.await.unwrap().unwrap();
    assert_eq!(resumed_from.load(Ordering::Acquire), partial_size);
    assert_eq!(
        std::fs::read(destination.path().join("large.bin")).unwrap(),
        contents
    );
    assert!(!partial.path().exists());
}
