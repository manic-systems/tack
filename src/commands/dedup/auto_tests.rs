// SPDX-License-Identifier: EUPL-1.2

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    slice,
};

use super::{
    AutoFollowAliases,
    LockObservation,
    restrict_to_seed_identity,
    scan_input,
};
use crate::{
    fetch::CompareStatus,
    lock::{
        LockFile,
        LockedNode,
    },
    pins,
};

fn github_node_in(owner: &str, repo: &str, rev: &str) -> LockedNode {
    LockedNode::new_github(owner, repo, rev, "sha256-n", 0)
}

fn node_rev(node: &LockedNode) -> &str {
    node.forge_rev().unwrap()
}

#[test]
fn auto_dedup_prefers_branch_status_over_timestamp() {
    let winner = LockObservation::choose(
        vec![
            LockObservation::new(300, github_node_in("o", "r", "base")),
            LockObservation::new(100, github_node_in("o", "r", "ahead")),
        ],
        |base, head| {
            match (node_rev(base), node_rev(head)) {
                ("base", "ahead") => Some(CompareStatus::Ahead),
                _ => None,
            }
        },
    )
    .unwrap();

    assert_eq!(node_rev(&winner), "ahead");
}

#[test]
fn restrict_to_seed_identity_drops_foreign_repositories() {
    let mut obs = vec![
        LockObservation::new(100, github_node_in("o", "r", "current")),
        LockObservation::new(900, github_node_in("fork", "r", "foreign")),
        LockObservation::new(800, github_node_in("o", "r", "sibling")),
    ];
    restrict_to_seed_identity(&mut obs);

    let revs = obs
        .iter()
        .map(|entry| node_rev(&entry.node))
        .collect::<Vec<_>>();
    assert_eq!(revs, vec!["current", "sibling"]);
}

fn pin(raw: &str) -> pins::Input {
    pins::PinsDoc::parse(raw)
        .unwrap()
        .inputs()
        .unwrap()
        .pop()
        .unwrap()
}

fn write(root: &Path, file: &str, body: &str) {
    let path = root.join(file);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

/// a flake.lock whose one input `u` locks `github:o/u` at `rev`
fn flake_lock_at(rev: &str) -> String {
    format!(
        r#"{{"root":"root","nodes":{{"root":{{"inputs":{{"u":"u"}}}},"u":{{"locked":{{"type":"github","owner":"o","repo":"u","rev":"{rev}"}}}}}}}}"#
    )
}

fn seeds(input: &pins::Input, raw_lock: &str, tack_dir: &Path) -> Vec<String> {
    let lock = LockFile::parse(raw_lock).unwrap();
    let all_follow = BTreeMap::from([("u".to_owned(), "utils".to_owned())]);
    let aliases = AutoFollowAliases::from_inputs(slice::from_ref(input), &all_follow);
    scan_input(input, &aliases, &lock, tack_dir)
        .map(|batch| {
            batch
                .observations
                .iter()
                .map(|&(_, ref obs)| node_rev(&obs.node).to_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// seeding reads the flake.lock of a path pin from disk, and of a patched pin
/// from its patched tree, as the resolver evaluates them
#[test]
fn path_pins_and_patched_trees_seed_auto_pins() {
    let tmp = tempfile::tempdir().unwrap();
    let tack_dir = tmp.path().join(".tack");
    fs::create_dir_all(&tack_dir).unwrap();
    write(tmp.path(), "c/flake.lock", &flake_lock_at("path"));
    write(tmp.path(), "patched/flake.lock", &flake_lock_at("patched"));

    let path_pin = pin("[inputs.c]\nurl = \"path:./c\"\n");
    let path_lock = r#"{"c": {"type": "path", "path": "../c"}}"#;
    assert_eq!(seeds(&path_pin, path_lock, &tack_dir), ["path"]);

    let patched_pin = pin("[inputs.c]\nurl = \"path:./c\"\npatches = [ \"c.patch\" ]\n");
    let patched = tmp.path().join("patched");
    let patched_lock = format!(
        r#"{{"c": {{"type": "path", "path": "../c", "patched": {{"path": "{}", "narHash": "sha256-p", "patches": []}}}}}}"#,
        patched.display()
    );
    assert_eq!(seeds(&patched_pin, &patched_lock, &tack_dir), ["patched"]);
}
