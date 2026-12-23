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

/// seeding reads the flake in the pin's `dir`, as the resolver does, and a
/// copy in a directory of the source never seeds the auto pin, which the
/// resolver evaluates as the source's top
#[test]
fn seeding_honours_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let tack_dir = tmp.path().join(".tack");
    fs::create_dir_all(&tack_dir).unwrap();
    write(tmp.path(), "e/flake.lock", &flake_lock_at("top"));
    write(tmp.path(), "e/sub/flake.lock", &flake_lock_at("sub"));
    let in_dir =
        flake_lock_at("in-dir").replace(r#""rev":"in-dir""#, r#""rev":"in-dir","dir":"sub2""#);
    write(tmp.path(), "f/flake.lock", &in_dir);

    let in_sub = pin("[inputs.e]\nurl = \"path:./e\"\ndir = \"sub\"\n");
    let e_lock = r#"{"e": {"type": "path", "path": "../e"}}"#;
    assert_eq!(seeds(&in_sub, e_lock, &tack_dir), ["sub"]);

    let top = pin("[inputs.f]\nurl = \"path:./f\"\n");
    let f_lock = r#"{"f": {"type": "path", "path": "../f"}}"#;
    assert_eq!(seeds(&top, f_lock, &tack_dir), Vec::<String>::new());
}

/// a flake in a directory of a source is another flake, so an auto pin of
/// the source's top never moves to it, and one locked in a directory before
/// this stays there
#[test]
fn restrict_to_seed_identity_keeps_the_seeds_directory() {
    let mut in_dir = serde_json::json!({
        "type": "github", "owner": "o", "repo": "x", "rev": "in-dir", "dir": "sub2",
    });
    let mut obs = vec![
        LockObservation::new(100, github_node_in("o", "x", "current")),
        LockObservation::new(900, LockedNode::from_value(in_dir.clone()).unwrap()),
        LockObservation::new(800, github_node_in("o", "x", "sibling")),
    ];
    restrict_to_seed_identity(&mut obs);
    let revs = obs
        .iter()
        .map(|entry| node_rev(&entry.node))
        .collect::<Vec<_>>();
    assert_eq!(revs, ["current", "sibling"]);

    in_dir["rev"] = serde_json::json!("current");
    let mut locked_in_dir = vec![
        LockObservation::new(100, LockedNode::from_value(in_dir).unwrap()),
        LockObservation::new(900, github_node_in("o", "x", "top")),
    ];
    restrict_to_seed_identity(&mut locked_in_dir);
    assert_eq!(locked_in_dir.len(), 1);
}

/// a relative `path` in a pin's flake.lock is a directory of that flake: an
/// auto pin seeded with it would read the path from the project's `.tack`,
/// another directory, so it seeds nothing
#[test]
fn a_relative_path_seeds_no_auto_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let tack_dir = tmp.path().join(".tack");
    fs::create_dir_all(&tack_dir).unwrap();
    let relative = flake_lock_at("x").replace(
        r#"{"type":"github","owner":"o","repo":"u","rev":"x"}"#,
        r#"{"type":"path","path":"./u"}"#,
    );
    write(tmp.path(), "c/flake.lock", &relative);
    let input = pin("[inputs.c]\nurl = \"path:./c\"\n");
    let lock = LockFile::parse(r#"{"c": {"type": "path", "path": "../c"}}"#).unwrap();
    let all_follow = BTreeMap::from([("u".to_owned(), "utils".to_owned())]);
    let aliases = AutoFollowAliases::from_inputs(slice::from_ref(&input), &all_follow);

    let batch = scan_input(&input, &aliases, &lock, &tack_dir).unwrap();

    assert!(batch.diagnostics.is_empty());
    assert!(batch.observations.is_empty());
}
