const MAX_TRANSFER_REASON_CHARS: usize = 1024;

impl From<FileTransferTrigger> for WireFileTransferTrigger {
    fn from(value: FileTransferTrigger) -> Self {
        match value {
            FileTransferTrigger::Clipboard => Self::Clipboard,
            FileTransferTrigger::DragDrop => Self::DragDrop,
        }
    }
}

impl From<WireFileTransferTrigger> for FileTransferTrigger {
    fn from(value: WireFileTransferTrigger) -> Self {
        match value {
            WireFileTransferTrigger::Clipboard => Self::Clipboard,
            WireFileTransferTrigger::DragDrop => Self::DragDrop,
        }
    }
}

fn spawn_outgoing_file_transfer(
    prepared: Arc<PreparedTransfer>,
    address: SocketAddr,
    cancellation: CancellationToken,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
) -> Result<(), String> {
    crate::file_tasks::spawn(async move {
        let transfer_id = prepared.binding().transfer_id;
        let binding = prepared.binding().clone();
        let progress_tx = event_tx.clone();
        let reporter = move |progress| {
            let _ = progress_tx.try_send(NetworkEvent::TransferProgress(progress));
        };
        let result = async {
            let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(address))
                .await
                .map_err(|_| {
                    TransferTaskError::network("file transfer connection timed out".to_owned())
                })?
                .map_err(|error| TransferTaskError::network(error.to_string()))?;
            stream
                .set_nodelay(true)
                .map_err(|error| TransferTaskError::network(error.to_string()))?;
            let (mut reader, mut writer) = tokio::io::split(stream);
            timeout(
                CONTROL_WRITE_TIMEOUT,
                protocol::write_frame(&mut writer, &WireMessage::TransferHello { binding }),
            )
            .await
            .map_err(|_| {
                TransferTaskError::network("file transfer handshake timed out".to_owned())
            })?
            .map_err(TransferTaskError::protocol)?;
            crate::file_transfer::send_prepared(
                &prepared,
                &mut reader,
                &mut writer,
                &cancellation,
                &reporter,
            )
            .await
            .map(|_| TransferTaskResult::Sent)
            .map_err(TransferTaskError::transfer)
        }
        .await;
        let _ = event_tx
            .send(NetworkEvent::TransferFinished(transfer_id, result))
            .await;
    })
}

fn spawn_incoming_file_transfer(
    binding: TransferBinding,
    destination: PathBuf,
    offered: Vec<crate::file_transfer::OfferedRoot>,
    mut reader: ReadHalf<TcpStream>,
    mut writer: WriteHalf<TcpStream>,
    cancellation: CancellationToken,
    event_tx: tokio_mpsc::Sender<NetworkEvent>,
) -> Result<(), String> {
    crate::file_tasks::spawn(async move {
        let transfer_id = binding.transfer_id;
        let progress_tx = event_tx.clone();
        let reporter = move |progress| {
            let _ = progress_tx.try_send(NetworkEvent::TransferProgress(progress));
        };
        let result = crate::file_transfer::receive_offered_transfer(
            binding,
            &destination,
            &offered,
            &mut reader,
            &mut writer,
            &cancellation,
            &reporter,
        )
        .await
        .map(TransferTaskResult::Received)
        .map_err(TransferTaskError::transfer);
        let _ = event_tx
            .send(NetworkEvent::TransferFinished(transfer_id, result))
            .await;
    })
}

fn schedule_partial_cleanup(
    destination: PathBuf,
    transfer_id: FileTransferId,
    offered: Vec<crate::file_transfer::OfferedRoot>,
) {
    if let Err(error) = crate::file_tasks::spawn(async move {
        crate::file_transfer::cleanup::remove_transfer_partials(
            &destination,
            transfer_id,
            Some(&offered),
        )
        .await;
    }) {
        log::error!("could not schedule partial file cleanup: {error}");
    }
}

fn offered_receive_roots(
    items: &[FileOfferItem],
    promises: &[PromiseDestination],
) -> Vec<crate::file_transfer::OfferedRoot> {
    items
        .iter()
        .enumerate()
        .map(|(index, item)| crate::file_transfer::OfferedRoot {
            name: item.name.clone(),
            is_directory: item.is_directory,
            size: item.size,
            destination_name: promises
                .get(index)
                .and_then(|promise| promise.destination_path.file_name())
                .and_then(|name| name.to_str())
                .map(str::to_owned),
        })
        .collect()
}

fn finder_drop_destination(
    transfer_id: &str,
    item_count: usize,
    destinations: &[PromiseDestination],
) -> Option<PathBuf> {
    if destinations.len() != item_count || destinations.is_empty() {
        return None;
    }
    let parent = destinations
        .first()?
        .destination_path
        .parent()?
        .to_path_buf();
    let mut names = HashSet::new();
    for (index, destination) in destinations.iter().enumerate() {
        if destination.promise_id != format!("{transfer_id}:{index}")
            || !destination.destination_path.is_absolute()
            || destination.destination_path.parent() != Some(parent.as_path())
        {
            return None;
        }
        let name = destination.destination_path.file_name()?.to_str()?;
        NormalizedRelativePath::parse(name.to_owned()).ok()?;
        if name.contains('/') || !names.insert(name.to_lowercase()) {
            return None;
        }
    }
    Some(parent)
}

fn quick_offer_items(paths: &[PathBuf]) -> Result<Vec<FileOfferItem>, String> {
    if paths.is_empty() || paths.len() > 4096 {
        return Err("select between 1 and 4096 files or folders".to_owned());
    }
    let mut used = HashSet::new();
    let items = paths
        .iter()
        .map(|path| {
            if !path.is_absolute() {
                return Err(format!("path is not absolute: {}", path.display()));
            }
            let metadata = std::fs::symlink_metadata(path).map_err(|error| error.to_string())?;
            if metadata.file_type().is_symlink() || (!metadata.is_file() && !metadata.is_dir()) {
                return Err(format!("unsupported file type: {}", path.display()));
            }
            let original = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| format!("invalid file name: {}", path.display()))?;
            let name = unique_offer_name(original, metadata.is_file(), &mut used)?;
            Ok(FileOfferItem {
                name,
                is_directory: metadata.is_dir(),
                size: metadata.is_file().then_some(metadata.len()),
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    validate_offer_items(&items)?;
    Ok(items)
}

fn unique_offer_name(
    name: &str,
    is_file: bool,
    used: &mut HashSet<String>,
) -> Result<String, String> {
    NormalizedRelativePath::parse(name.to_owned()).map_err(|error| error.to_string())?;
    if used.insert(name.to_lowercase()) {
        return Ok(name.to_owned());
    }
    for index in 2..=4096 {
        let candidate = if is_file {
            name.rsplit_once('.')
                .filter(|(stem, extension)| !stem.is_empty() && !extension.is_empty())
                .map(|(stem, extension)| format!("{stem} ({index}).{extension}"))
                .unwrap_or_else(|| format!("{name} ({index})"))
        } else {
            format!("{name} ({index})")
        };
        NormalizedRelativePath::parse(candidate.clone()).map_err(|error| error.to_string())?;
        if used.insert(candidate.to_lowercase()) {
            return Ok(candidate);
        }
    }
    Err("could not assign unique file names".to_owned())
}

fn validate_offer_items(items: &[FileOfferItem]) -> Result<(), String> {
    if items.is_empty() || items.len() > 4096 {
        return Err("invalid file offer item count".to_owned());
    }
    let mut used = HashSet::new();
    let mut total = 0_u64;
    for item in items {
        NormalizedRelativePath::parse(item.name.clone()).map_err(|error| error.to_string())?;
        if item.name.contains('/') || !used.insert(item.name.to_lowercase()) {
            return Err("invalid or duplicate offered file name".to_owned());
        }
        match (item.is_directory, item.size) {
            (true, None) => {}
            (false, Some(size)) => {
                total = total
                    .checked_add(size)
                    .ok_or_else(|| "offered file sizes overflow".to_owned())?;
            }
            _ => return Err("offered file metadata is inconsistent".to_owned()),
        }
    }
    Ok(())
}

fn display_name(names: &[String]) -> String {
    match names {
        [] => "Files".to_owned(),
        [name] => name.clone(),
        _ => format!("{} items", names.len()),
    }
}

fn file_clipboard_destination(transfer_id: FileTransferId) -> PathBuf {
    file_clipboard_cache_root().join(transfer_id.to_string())
}

fn file_clipboard_cache_root() -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("mac-mirror")
        .join("file-clipboard")
}

fn is_terminal_status(status: FileTransferStatus) -> bool {
    matches!(
        status,
        FileTransferStatus::Completed | FileTransferStatus::Failed | FileTransferStatus::Cancelled
    )
}

fn bounded_transfer_reason(reason: String) -> String {
    reason.chars().take(MAX_TRANSFER_REASON_CHARS).collect()
}

#[cfg(test)]
mod finder_drop_tests {
    use super::*;

    #[test]
    fn finder_collision_names_are_accepted_and_passed_to_receiver() {
        let parent = std::env::temp_dir().join("mac-mirror-drop-test");
        let items = vec![
            FileOfferItem {
                name: "report.txt".to_owned(),
                is_directory: false,
                size: Some(4),
            },
            FileOfferItem {
                name: "Photos".to_owned(),
                is_directory: true,
                size: None,
            },
        ];
        let destinations = vec![
            PromiseDestination {
                promise_id: "transfer:0".to_owned(),
                destination_path: parent.join("report 2.txt"),
            },
            PromiseDestination {
                promise_id: "transfer:1".to_owned(),
                destination_path: parent.join("Photos 2"),
            },
        ];

        assert_eq!(
            finder_drop_destination("transfer", items.len(), &destinations),
            Some(parent)
        );
        let offered = offered_receive_roots(&items, &destinations);
        assert_eq!(offered[0].name, "report.txt");
        assert_eq!(offered[0].destination_name.as_deref(), Some("report 2.txt"));
        assert_eq!(offered[1].name, "Photos");
        assert_eq!(offered[1].destination_name.as_deref(), Some("Photos 2"));
    }

    #[test]
    fn finder_drop_rejects_mismatched_promises_or_duplicate_names() {
        let parent = std::env::temp_dir().join("mac-mirror-drop-test");
        let mut destinations = vec![
            PromiseDestination {
                promise_id: "transfer:0".to_owned(),
                destination_path: parent.join("one.txt"),
            },
            PromiseDestination {
                promise_id: "transfer:1".to_owned(),
                destination_path: parent.join("ONE.txt"),
            },
        ];
        assert!(finder_drop_destination("transfer", 2, &destinations).is_none());
        destinations[1].destination_path = parent.join("two.txt");
        destinations[1].promise_id = "other-transfer:1".to_owned();
        assert!(finder_drop_destination("transfer", 2, &destinations).is_none());
        destinations[1].promise_id = "transfer:1".to_owned();
        destinations[1].destination_path = parent.join("other-folder").join("two.txt");
        assert!(finder_drop_destination("transfer", 2, &destinations).is_none());
    }
}
