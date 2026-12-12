use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};
use tokio::fs::{self, File};
use tokio::io::AsyncReadExt;

use super::{
    CancellationToken, FILE_TRANSFER_VERSION, MAX_MANIFEST_ENTRIES, ManifestEntry,
    ManifestEntryKind, NormalizedRelativePath, PreparedTransfer, ProgressReporter, Sha256Digest,
    TrackingReporter, TransferBinding, TransferError, TransferManifest, TransferStage, report,
    report_terminal,
};

const HASH_BUFFER_SIZE: usize = 256 * 1024;

struct ScannedEntry {
    entry: ManifestEntry,
    source: PathBuf,
}

pub async fn prepare_transfer(
    binding: TransferBinding,
    roots: &[PathBuf],
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
) -> Result<PreparedTransfer, TransferError> {
    let tracked = TrackingReporter::new(progress, 0);
    let result = prepare_transfer_inner(binding.clone(), roots, cancellation, &tracked).await;
    if let Err(error) = &result {
        let (bytes, total, path) = tracked.latest();
        report_terminal(progress, binding.transfer_id, bytes, total, path, error);
    }
    result
}

async fn prepare_transfer_inner(
    binding: TransferBinding,
    roots: &[PathBuf],
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
) -> Result<PreparedTransfer, TransferError> {
    if roots.is_empty() {
        return Err(TransferError::InvalidManifest("no source paths".to_owned()));
    }
    if roots.len() > MAX_MANIFEST_ENTRIES {
        return Err(TransferError::InvalidManifest(
            "too many manifest entries".to_owned(),
        ));
    }
    let mut used_roots = HashSet::new();
    let mut root_paths = Vec::with_capacity(roots.len());
    let mut stack = Vec::with_capacity(roots.len());
    for root in roots {
        cancellation.check()?;
        let metadata = fs::symlink_metadata(root).await?;
        validate_source_type(root, &metadata)?;
        let original = root
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| TransferError::InvalidPath(root.display().to_string()))?;
        let relative = unique_root_path(original, metadata.is_file(), &mut used_roots)?;
        root_paths.push(relative.clone());
        stack.push((root.clone(), relative));
    }
    let mut scanned = Vec::new();
    while let Some((source, relative)) = stack.pop() {
        cancellation.check()?;
        if scanned.len() >= MAX_MANIFEST_ENTRIES {
            return Err(TransferError::InvalidManifest(
                "too many manifest entries".to_owned(),
            ));
        }
        let metadata = fs::symlink_metadata(&source).await?;
        validate_source_type(&source, &metadata)?;
        if metadata.is_file() {
            scanned.push(ScannedEntry {
                entry: ManifestEntry {
                    path: relative,
                    kind: ManifestEntryKind::File,
                    size: metadata.len(),
                    sha256: None,
                },
                source,
            });
            continue;
        }
        scanned.push(ScannedEntry {
            entry: ManifestEntry {
                path: relative.clone(),
                kind: ManifestEntryKind::Directory,
                size: 0,
                sha256: None,
            },
            source: source.clone(),
        });
        let mut children = Vec::new();
        let mut directory = fs::read_dir(&source).await?;
        while let Some(child) = directory.next_entry().await? {
            cancellation.check()?;
            if scanned.len() + stack.len() + children.len() >= MAX_MANIFEST_ENTRIES {
                return Err(TransferError::InvalidManifest(
                    "too many manifest entries".to_owned(),
                ));
            }
            let child_path = child.path();
            let name = child
                .file_name()
                .to_str()
                .ok_or_else(|| TransferError::InvalidPath(child_path.display().to_string()))?
                .to_owned();
            children.push((child_path, relative.child(&name)?));
        }
        children.sort_by(|left, right| left.1.cmp(&right.1));
        stack.extend(children.into_iter().rev());
    }
    scanned.sort_by(|left, right| left.entry.path.cmp(&right.entry.path));
    let total_bytes = scanned.iter().try_fold(0_u64, |total, item| {
        total
            .checked_add(item.entry.size)
            .ok_or_else(|| TransferError::InvalidManifest("total byte count overflow".to_owned()))
    })?;
    report(
        progress,
        binding.transfer_id,
        TransferStage::Preparing,
        0,
        total_bytes,
        None,
    );
    let mut prepared_bytes = 0_u64;
    for item in &mut scanned {
        if item.entry.kind == ManifestEntryKind::File {
            item.entry.sha256 = Some(
                hash_source(
                    &item.source,
                    &item.entry,
                    cancellation,
                    progress,
                    binding.transfer_id,
                    &mut prepared_bytes,
                    total_bytes,
                )
                .await?,
            );
        }
    }
    let manifest = TransferManifest {
        version: FILE_TRANSFER_VERSION,
        transfer_id: binding.transfer_id,
        entries: scanned.iter().map(|item| item.entry.clone()).collect(),
        total_bytes,
    };
    manifest.validate()?;
    let sources = scanned
        .into_iter()
        .filter(|item| item.entry.kind == ManifestEntryKind::File)
        .map(|item| (item.entry.path, item.source))
        .collect();
    Ok(PreparedTransfer {
        binding,
        manifest,
        sources,
        root_paths,
    })
}

pub(super) fn validate_manifest(manifest: &TransferManifest) -> Result<(), TransferError> {
    if manifest.version != FILE_TRANSFER_VERSION {
        return Err(TransferError::UnsupportedVersion(manifest.version));
    }
    if manifest.entries.is_empty() || manifest.entries.len() > MAX_MANIFEST_ENTRIES {
        return Err(TransferError::InvalidManifest(
            "manifest entry count is invalid".to_owned(),
        ));
    }
    let mut paths = HashSet::new();
    let mut files = HashSet::new();
    let mut total = 0_u64;
    for entry in &manifest.entries {
        NormalizedRelativePath::parse(entry.path.as_str().to_owned())?;
        let folded = entry.path.as_str().to_lowercase();
        if !paths.insert(folded.clone()) {
            return Err(TransferError::InvalidManifest(
                "manifest contains colliding paths".to_owned(),
            ));
        }
        match entry.kind {
            ManifestEntryKind::Directory if entry.size == 0 && entry.sha256.is_none() => {}
            ManifestEntryKind::File if entry.sha256.is_some() => {
                total = total.checked_add(entry.size).ok_or_else(|| {
                    TransferError::InvalidManifest("total byte count overflow".to_owned())
                })?;
                files.insert(folded);
            }
            _ => {
                return Err(TransferError::InvalidManifest(
                    "manifest entry metadata is inconsistent".to_owned(),
                ));
            }
        }
    }
    for path in &paths {
        for (index, _) in path.match_indices('/') {
            if files.contains(&path[..index]) {
                return Err(TransferError::InvalidManifest(
                    "a file is used as a parent directory".to_owned(),
                ));
            }
        }
    }
    if total != manifest.total_bytes {
        return Err(TransferError::InvalidManifest(
            "manifest total does not match its files".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn validate_offered_roots(
    manifest: &TransferManifest,
    offered: &[super::OfferedRoot],
) -> Result<(), TransferError> {
    if offered.is_empty() || offered.len() > MAX_MANIFEST_ENTRIES {
        return Err(TransferError::InvalidManifest(
            "offered root count is invalid".to_owned(),
        ));
    }
    let roots = offered
        .iter()
        .map(|item| (item.name.as_str(), item))
        .collect::<HashMap<_, _>>();
    if roots.len() != offered.len() {
        return Err(TransferError::InvalidManifest(
            "duplicate offered roots".to_owned(),
        ));
    }
    let mut matched = 0;
    for entry in &manifest.entries {
        let mut components = entry.path.as_str().split('/');
        let first = components.next().unwrap_or_default();
        let item = roots.get(first).ok_or_else(|| {
            TransferError::InvalidManifest(format!(
                "manifest path {} is outside the accepted roots",
                entry.path
            ))
        })?;
        if components.next().is_some() {
            if !item.is_directory {
                return Err(TransferError::InvalidManifest(format!(
                    "manifest path {} descends from an offered file",
                    entry.path
                )));
            }
            continue;
        }
        matched += 1;
        let kind_matches = matches!(entry.kind, ManifestEntryKind::Directory) == item.is_directory;
        let size_matches = item.is_directory || item.size.is_some_and(|size| size == entry.size);
        if !kind_matches || !size_matches {
            return Err(TransferError::InvalidManifest(format!(
                "manifest metadata for {} does not match the offer",
                item.name
            )));
        }
    }
    if matched != roots.len() {
        return Err(TransferError::InvalidManifest(
            "manifest roots do not match the accepted offer".to_owned(),
        ));
    }
    Ok(())
}

async fn hash_source(
    path: &Path,
    entry: &ManifestEntry,
    cancellation: &CancellationToken,
    progress: &dyn ProgressReporter,
    id: super::TransferId,
    prepared_bytes: &mut u64,
    total_bytes: u64,
) -> Result<Sha256Digest, TransferError> {
    let metadata = fs::symlink_metadata(path).await?;
    validate_source_type(path, &metadata)?;
    if metadata.len() != entry.size {
        return Err(TransferError::SourceChanged(path.to_path_buf()));
    }
    let mut file = File::open(path).await?;
    let mut hasher = Sha256::new();
    let mut read_bytes = 0_u64;
    let mut buffer = vec![0_u8; HASH_BUFFER_SIZE];
    loop {
        cancellation.check()?;
        let count = file.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
        read_bytes += count as u64;
        *prepared_bytes += count as u64;
        report(
            progress,
            id,
            TransferStage::Preparing,
            *prepared_bytes,
            total_bytes,
            Some(entry.path.clone()),
        );
    }
    let final_metadata = fs::symlink_metadata(path).await?;
    validate_source_type(path, &final_metadata)?;
    if read_bytes != entry.size || final_metadata.len() != entry.size {
        return Err(TransferError::SourceChanged(path.to_path_buf()));
    }
    Ok(hasher.finalize().into())
}

fn validate_source_type(path: &Path, metadata: &std::fs::Metadata) -> Result<(), TransferError> {
    if metadata.file_type().is_symlink() {
        Err(TransferError::Symlink(path.to_path_buf()))
    } else if metadata.is_file() || metadata.is_dir() {
        Ok(())
    } else {
        Err(TransferError::UnsupportedFileType(path.to_path_buf()))
    }
}

fn unique_root_path(
    name: &str,
    is_file: bool,
    used: &mut HashSet<String>,
) -> Result<NormalizedRelativePath, TransferError> {
    let original = NormalizedRelativePath::parse(name.to_owned())?;
    if used.insert(original.as_str().to_lowercase()) {
        return Ok(original);
    }
    for index in 2..=MAX_MANIFEST_ENTRIES {
        let candidate = suffixed_name(name, index, is_file);
        let relative = NormalizedRelativePath::parse(candidate)?;
        if used.insert(relative.as_str().to_lowercase()) {
            return Ok(relative);
        }
    }
    Err(TransferError::InvalidManifest(
        "could not assign unique root names".to_owned(),
    ))
}

fn suffixed_name(name: &str, index: usize, is_file: bool) -> String {
    if is_file
        && let Some((stem, extension)) = name.rsplit_once('.')
        && !stem.is_empty()
        && !extension.is_empty()
    {
        return format!("{stem} ({index}).{extension}");
    }
    format!("{name} ({index})")
}
