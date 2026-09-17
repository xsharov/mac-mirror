fn file_shelf_destination(transfer_id: FileTransferId) -> PathBuf {
    dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("mac-mirror")
        .join("file-shelf")
        .join(transfer_id.to_string())
}

fn shelf_received_paths(
    received: &ReceivedTransfer,
    items: &[FileOfferItem],
) -> Result<Vec<PathBuf>, String> {
    use crate::file_transfer::ManifestEntryKind;

    validate_offer_items(items)?;
    if !received.destination.is_absolute() {
        return Err("received file shelf destination must be absolute".to_owned());
    }
    let mut roots = HashMap::new();
    for entry in &received.manifest.entries {
        if !entry.path.as_str().contains('/') && roots.insert(entry.path.as_str(), entry).is_some()
        {
            return Err("received file shelf contains duplicate roots".to_owned());
        }
    }
    if roots.len() != items.len() {
        return Err("received file shelf roots do not match the offer".to_owned());
    }
    let mut paths = Vec::with_capacity(items.len());
    for item in items {
        let root = roots
            .get(item.name.as_str())
            .ok_or_else(|| format!("received file shelf is missing {}", item.name))?;
        let is_directory = root.kind == ManifestEntryKind::Directory;
        if is_directory != item.is_directory || (!is_directory && item.size != Some(root.size)) {
            return Err(format!(
                "received file shelf metadata does not match {}",
                item.name
            ));
        }
        paths.push(root.path.join_to(&received.destination));
    }
    for entry in &received.manifest.entries {
        let (name, child) = entry
            .path
            .as_str()
            .split_once('/')
            .map_or((entry.path.as_str(), false), |(name, _)| (name, true));
        let Some(root) = roots.get(name) else {
            return Err("received file shelf contains an unoffered root".to_owned());
        };
        if child && root.kind != ManifestEntryKind::Directory {
            return Err("received file shelf contains a child of a regular file".to_owned());
        }
    }
    Ok(paths)
}

#[cfg(test)]
mod shelf_tests {
    use super::*;
    use crate::file_transfer::{
        FILE_TRANSFER_VERSION, ManifestEntry, ManifestEntryKind, TransferManifest,
    };

    fn received(entries: Vec<ManifestEntry>) -> ReceivedTransfer {
        let binding = TransferBinding::random(91);
        ReceivedTransfer {
            destination: file_shelf_destination(binding.transfer_id),
            manifest: TransferManifest {
                version: FILE_TRANSFER_VERSION,
                transfer_id: binding.transfer_id,
                total_bytes: entries.iter().map(|entry| entry.size).sum(),
                entries,
            },
            binding,
        }
    }

    fn file(name: &str, size: u64) -> ManifestEntry {
        ManifestEntry {
            path: NormalizedRelativePath::parse(name).unwrap(),
            kind: ManifestEntryKind::File,
            size,
            sha256: Some([7; 32]),
        }
    }

    fn directory(name: &str) -> ManifestEntry {
        ManifestEntry {
            path: NormalizedRelativePath::parse(name).unwrap(),
            kind: ManifestEntryKind::Directory,
            size: 0,
            sha256: None,
        }
    }

    fn offered(name: &str, size: Option<u64>) -> FileOfferItem {
        FileOfferItem {
            name: name.to_owned(),
            is_directory: size.is_none(),
            size,
        }
    }

    #[test]
    fn staged_single_file_exposes_file_url_without_container() {
        let received = received(vec![file("report.txt", 4)]);
        let paths = shelf_received_paths(&received, &[offered("report.txt", Some(4))]).unwrap();
        assert_eq!(paths, vec![received.destination.join("report.txt")]);
        assert_ne!(paths[0], received.destination);
    }

    #[test]
    fn staged_folder_exposes_only_top_level_folder_without_nested_children() {
        let received = received(vec![directory("Photos"), file("Photos/image.bin", 8)]);
        let paths = shelf_received_paths(&received, &[offered("Photos", None)]).unwrap();
        assert_eq!(paths, vec![received.destination.join("Photos")]);
    }

    #[test]
    fn mixed_batch_preserves_offered_order_and_keeps_clipboard_cache_separate() {
        let received = received(vec![
            directory("Photos"),
            file("Photos/image.bin", 8),
            file("note.txt", 4),
        ]);
        let items = [offered("note.txt", Some(4)), offered("Photos", None)];
        assert_eq!(
            shelf_received_paths(&received, &items).unwrap(),
            vec![
                received.destination.join("note.txt"),
                received.destination.join("Photos")
            ]
        );
        assert_ne!(
            received.destination,
            file_clipboard_destination(received.binding.transfer_id)
        );
        assert_ne!(
            received.destination,
            file_shelf_destination(FileTransferId::random())
        );
    }

    #[test]
    fn staged_roots_reject_mismatched_offers() {
        let items = [offered("report.txt", Some(4))];
        for entries in [
            vec![file("report.txt", 5)],
            vec![directory("report.txt")],
            vec![file("other.txt", 4)],
            vec![file("report.txt", 4), file("extra.bin", 1)],
            vec![file("report.txt", 4), file("extra/secret.bin", 1)],
            vec![file("report.txt", 4), file("report.txt/secret.bin", 1)],
            vec![file("report.txt", 4), file("report.txt", 4)],
        ] {
            assert!(shelf_received_paths(&received(entries), &items).is_err());
        }
    }
}
