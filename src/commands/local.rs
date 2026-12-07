// SPDX-License-Identifier: EUPL-1.2

//! trees tack reads from disk, as the resolver does, instead of fetching them

use std::{
    fs,
    io::{
        self,
        ErrorKind,
    },
    path::{
        Path,
        PathBuf,
    },
};

use crate::lock::LockedNode;

/// a path pin's directory: the lock keeps a path inside the project relative
/// to the directory holding pins.toml, which is where the resolver reads it
/// from
pub(super) fn path_pin_root(node: &LockedNode, tack_dir: &Path) -> Option<PathBuf> {
    let LockedNode::Path { ref path, .. } = *node else {
        return None;
    };
    Some(tack_dir.join(path))
}

/// `file` of the tree at `root`, [`None`] when it doesn't exist or leads out
/// of the tree
pub(super) fn read_in_tree(root: &Path, file: &str) -> io::Result<Option<String>> {
    let Some(tree_root) = found(root.canonicalize())? else {
        return Ok(None);
    };
    let Some(path) = found(tree_root.join(file).canonicalize())? else {
        return Ok(None);
    };
    if !path.starts_with(&tree_root) {
        return Ok(None);
    }
    found(fs::read_to_string(path))
}

fn found<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

#[cfg(test)]
#[path = "local_tests.rs"]
mod tests;
