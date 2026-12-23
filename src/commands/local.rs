// SPDX-License-Identifier: EUPL-1.2

//! trees tack reads from disk, as the resolver does, instead of fetching them

use std::path::{
    Path,
    PathBuf,
};

use crate::{
    lock::{
        LockFile,
        LockedNode,
    },
    pins,
};

/// where the resolver reads a pin's files from
pub(super) enum PinSource<'a> {
    /// its patched tree, or a path pin's directory
    Local(PathBuf),
    Locked(&'a LockedNode),
}

pub(super) struct Located<'a> {
    pub source:  PinSource<'a>,
    /// why `source` is the unpatched tree of a pin the resolver evaluates
    /// patched, and how to fix it
    pub unbuilt: Option<String>,
}

/// a patched pin's patched tree, a path pin's directory, or else its locked
/// source
pub(super) fn locate<'a>(
    input: &pins::Input,
    node: &'a LockedNode,
    lock: &LockFile,
    tack_dir: &Path,
) -> Located<'a> {
    let unbuilt = if input.patches.is_empty() {
        None
    } else {
        match lock.patched(&input.name) {
            Some(tree) if tree.path.exists() => {
                return Located {
                    source:  PinSource::Local(tree.path.as_path().to_owned()),
                    unbuilt: None,
                };
            },
            Some(_) => {
                Some(format!(
                    "its patched tree is not in the nix store (run `tack materialize {}`)",
                    input.name
                ))
            },
            None => {
                Some(format!(
                    "it has patches but no patched tree (run `tack update {}`)",
                    input.name
                ))
            },
        }
    };
    let source = path_pin_root(node, tack_dir).map_or(PinSource::Locked(node), PinSource::Local);
    Located { source, unbuilt }
}

/// a path pin's directory: the lock keeps a path inside the project relative
/// to the directory holding pins.toml, which is where the resolver reads it
/// from
pub(super) fn path_pin_root(node: &LockedNode, tack_dir: &Path) -> Option<PathBuf> {
    let LockedNode::Path { ref path, .. } = *node else {
        return None;
    };
    Some(tack_dir.join(path))
}

#[cfg(test)]
#[path = "local_tests.rs"]
mod tests;
