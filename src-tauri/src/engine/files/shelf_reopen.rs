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
    items
        .iter()
        .map(|item| {
            NormalizedRelativePath::parse(item.name.clone())
                .map(|path| path.join_to(destination))
                .map_err(|error| error.to_string())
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
        let destination = std::env::temp_dir().join("shelf-reopen");
        assert_eq!(
            reopened_shelf_paths(
                true,
                FileTransferStatus::Completed,
                Some(&destination),
                &items()
            )
            .unwrap(),
            Some(vec![
                destination.join("note.txt"),
                destination.join("Photos")
            ]),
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
