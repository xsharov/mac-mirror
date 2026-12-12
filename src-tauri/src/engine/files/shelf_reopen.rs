impl Engine {
    fn open_file_shelf(&self, transfer_id: &str) -> Result<(), String> {
        let id = self
            .file_transfer_id(transfer_id)
            .ok_or_else(|| "file transfer not found".to_owned())?;
        let transfer = self
            .file_transfers
            .get(&id)
            .ok_or_else(|| "file transfer not found".to_owned())?;
        if transfer.snapshot.direction != FileTransferDirection::Incoming
            || transfer.snapshot.trigger != FileTransferTrigger::DragDrop
        {
            return Err(
                "only received drag-and-drop files have a received files window".to_owned(),
            );
        }
        let ManagedFileTransferRole::Incoming {
            items, destination, ..
        } = &transfer.role
        else {
            return Err("received file transfer has no incoming files".to_owned());
        };
        let paths = reopened_shelf_paths(
            transfer.finalized,
            transfer.snapshot.status,
            destination.as_deref(),
            items,
        )?;
        let bridge = self
            .file_bridge
            .as_ref()
            .filter(|bridge| bridge.supports_file_shelf())
            .ok_or_else(|| "incoming file window is unavailable".to_owned())?;
        bridge.show_file_shelf(transfer_id, items)?;
        if let Some(paths) = paths {
            bridge.complete_file_shelf(transfer_id, &paths)
        } else {
            match transfer.snapshot.status {
                FileTransferStatus::Failed => bridge.fail_file_shelf(
                    transfer_id,
                    if transfer.snapshot.error.is_empty() {
                        "Transfer failed"
                    } else {
                        &transfer.snapshot.error
                    },
                ),
                FileTransferStatus::Cancelled => {
                    bridge.fail_file_shelf(transfer_id, "Transfer cancelled")
                }
                _ => bridge.update_file_shelf(
                    transfer_id,
                    transfer.snapshot.bytes_done,
                    transfer.snapshot.total_bytes,
                ),
            }
        }
    }
}

fn reopened_shelf_paths(
    finalized: bool,
    status: FileTransferStatus,
    destination: Option<&std::path::Path>,
    items: &[FileOfferItem],
) -> Result<Option<Vec<PathBuf>>, String> {
    if !finalized || status != FileTransferStatus::Completed {
        return Ok(None);
    }
    validate_offer_items(items)?;
    let destination = destination
        .filter(|path| path.is_absolute())
        .ok_or_else(|| "received file shelf destination is unavailable".to_owned())?;
    if !destination
        .symlink_metadata()
        .is_ok_and(|metadata| metadata.is_dir())
    {
        return Err("received file shelf destination is no longer available".to_owned());
    }
    items
        .iter()
        .map(|item| {
            let path = NormalizedRelativePath::parse(item.name.clone())
                .map_err(|error| error.to_string())?
                .join_to(destination);
            let valid = path.symlink_metadata().is_ok_and(|metadata| {
                if item.is_directory {
                    metadata.is_dir()
                } else {
                    metadata.is_file() && Some(metadata.len()) == item.size
                }
            });
            if !valid {
                return Err(format!(
                    "received item is missing or changed: {}",
                    item.name
                ));
            }
            Ok(path)
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

#[cfg(test)]
mod shelf_reopen_tests {
    use super::*;

    fn items() -> Vec<FileOfferItem> {
        vec![
            FileOfferItem {
                name: "note.txt".to_owned(),
                is_directory: false,
                size: Some(4),
            },
            FileOfferItem {
                name: "Photos".to_owned(),
                is_directory: true,
                size: None,
            },
        ]
    }

    #[test]
    fn reopened_completed_shelf_exposes_original_roots_in_offer_order() {
        let cache = tempfile::tempdir().unwrap();
        let destination = cache.path();
        std::fs::write(destination.join("note.txt"), b"note").unwrap();
        std::fs::create_dir(destination.join("Photos")).unwrap();
        assert_eq!(
            reopened_shelf_paths(
                true,
                FileTransferStatus::Completed,
                Some(destination),
                &items()
            )
            .unwrap(),
            Some(vec![
                destination.join("note.txt"),
                destination.join("Photos")
            ]),
        );
        std::fs::write(destination.join("note.txt"), b"changed").unwrap();
        assert!(
            reopened_shelf_paths(
                true,
                FileTransferStatus::Completed,
                Some(destination),
                &items()
            )
            .is_err()
        );
        std::fs::remove_file(destination.join("note.txt")).unwrap();
        assert!(
            reopened_shelf_paths(
                true,
                FileTransferStatus::Completed,
                Some(destination),
                &items()
            )
            .is_err()
        );
    }

    #[test]
    fn pending_failed_cancelled_and_unfinalized_transfers_never_expose_files() {
        for status in [
            FileTransferStatus::Preparing,
            FileTransferStatus::Connecting,
            FileTransferStatus::Transferring,
            FileTransferStatus::Failed,
            FileTransferStatus::Cancelled,
        ] {
            assert!(
                reopened_shelf_paths(true, status, None, &items())
                    .unwrap()
                    .is_none()
            );
        }
        assert!(
            reopened_shelf_paths(false, FileTransferStatus::Completed, None, &items())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn completed_shelf_rejects_missing_destination_and_nested_roots() {
        assert!(reopened_shelf_paths(true, FileTransferStatus::Completed, None, &items()).is_err());
        let destination = std::env::temp_dir().join("shelf-reopen");
        let mut items = items();
        items[0].name = "subdir/note.txt".to_owned();
        assert!(
            reopened_shelf_paths(
                true,
                FileTransferStatus::Completed,
                Some(&destination),
                &items
            )
            .is_err()
        );
    }
}
