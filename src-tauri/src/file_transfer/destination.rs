use std::collections::{HashMap, HashSet};

use super::{NormalizedRelativePath, OfferedRoot, TransferError};

pub(super) struct DestinationRoots {
    names: HashMap<String, String>,
}

impl DestinationRoots {
    pub(super) fn new(offered: Option<&[OfferedRoot]>) -> Result<Self, TransferError> {
        let mut names = HashMap::new();
        let mut destinations = HashSet::new();
        for item in offered.unwrap_or_default() {
            let destination = item.destination_name.as_deref().unwrap_or(&item.name);
            for name in [item.name.as_str(), destination] {
                NormalizedRelativePath::parse(name)?;
                if name.contains('/') {
                    return Err(TransferError::InvalidPath(name.to_owned()));
                }
            }
            if !destinations.insert(destination.to_lowercase())
                || names
                    .insert(item.name.clone(), destination.to_owned())
                    .is_some()
            {
                return Err(TransferError::InvalidManifest(
                    "offered destination roots contain colliding names".to_owned(),
                ));
            }
        }
        Ok(Self { names })
    }

    pub(super) fn resolve(
        &self,
        path: &NormalizedRelativePath,
    ) -> Result<NormalizedRelativePath, TransferError> {
        let (root, remaining) = path
            .as_str()
            .split_once('/')
            .map_or((path.as_str(), None), |(root, remaining)| {
                (root, Some(remaining))
            });
        let Some(destination) = self.names.get(root) else {
            return Ok(path.clone());
        };
        NormalizedRelativePath::parse(match remaining {
            Some(remaining) => format!("{destination}/{remaining}"),
            None => destination.clone(),
        })
    }
}
