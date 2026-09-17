use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::{MAX_CHUNK_SIZE, NormalizedRelativePath, TransferError, TransferId};

pub(super) fn partial_path(
    final_path: &Path,
    id: TransferId,
    relative: &NormalizedRelativePath,
) -> Result<PathBuf, TransferError> {
    let parent = final_path
        .parent()
        .ok_or_else(|| TransferError::InvalidPath(relative.to_string()))?;
    let digest = Sha256::digest(relative.as_str().as_bytes());
    let mut suffix = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(&mut suffix, "{byte:02x}").expect("writing to a String cannot fail");
    }
    Ok(parent.join(format!(".mac-mirror-{id}-{suffix}.partial")))
}

pub(super) fn validate_chunk(position: u64, size: u64, data: &[u8]) -> Result<(), TransferError> {
    let end = position.checked_add(data.len() as u64);
    if data.is_empty() || data.len() > MAX_CHUNK_SIZE || end.is_none_or(|end| end > size) {
        Err(TransferError::Protocol("invalid file chunk".to_owned()))
    } else {
        Ok(())
    }
}
