use std::path::Path;

use tokio::fs;

use super::{NormalizedRelativePath, OfferedRoot, TransferId};

pub(crate) async fn remove_transfer_partials(
    root: &Path,
    transfer_id: TransferId,
    offered: Option<&[OfferedRoot]>,
) {
    let Ok(destinations) = super::destination::DestinationRoots::new(offered) else {
        return;
    };
    let prefix = format!(".mac-mirror-{transfer_id}-");
    let mut pending = vec![(root.to_path_buf(), offered.is_none())];
    if let Some(offered) = offered {
        pending.extend(
            offered
                .iter()
                .filter(|item| item.is_directory)
                .filter_map(|item| {
                    NormalizedRelativePath::parse(item.name.clone())
                        .and_then(|path| destinations.resolve(&path))
                        .ok()
                        .map(|path| (path.join_to(root), true))
                }),
        );
    }
    while let Some((directory, recursive)) = pending.pop() {
        let Ok(metadata) = fs::symlink_metadata(&directory).await else {
            continue;
        };
        if metadata.file_type().is_symlink() || !metadata.is_dir() {
            continue;
        }
        let Ok(mut entries) = fs::read_dir(directory).await else {
            continue;
        };
        loop {
            let entry = match entries.next_entry().await {
                Ok(Some(entry)) => entry,
                _ => break,
            };
            let Ok(file_type) = entry.file_type().await else {
                continue;
            };
            if recursive && file_type.is_dir() && !file_type.is_symlink() {
                pending.push((entry.path(), true));
            } else if file_type.is_file() && is_transfer_partial(&entry.path(), &prefix) {
                let _ = fs::remove_file(entry.path()).await;
            }
        }
    }
}

fn is_transfer_partial(path: &Path, prefix: &str) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with(prefix) && name.ends_with(".partial"))
}
