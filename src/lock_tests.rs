// SPDX-License-Identifier: EUPL-1.2

use std::fs;

use serde_json::{
    Value,
    json,
};

use super::{
    LockFile,
    LockedNode,
};

#[test]
fn save_preserves_unknown_lock_nodes() {
    let raw = r#"{
        "future": {"custom": true, "type": "mercurial"},
        "good": {"type": "github", "owner": "o", "repo": "r", "rev": "abc"}
    }"#;
    let lock = LockFile::parse(raw).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pins.lock.json");

    lock.save(&path).unwrap();

    let written = fs::read_to_string(&path).unwrap();
    let back = serde_json::from_str::<Value>(&written).unwrap();
    assert_eq!(
        back.pointer("/future/custom").and_then(Value::as_bool),
        Some(true)
    );
    assert_eq!(
        LockFile::parse(&written)
            .unwrap()
            .unknown_nodes()
            .collect::<Vec<_>>(),
        vec!["future"]
    );
}

#[test]
fn extra_lock_fields_survive_node_roundtrip() {
    let raw = r#"{"type":"github","owner":"o","repo":"r","ref":"nixos-unstable","rev":"abc","narHash":"sha256-z","lastModified":1700,"revCount":42}"#;
    let node = LockedNode::from_value(serde_json::from_str(raw).unwrap()).unwrap();
    let back = serde_json::to_value(&node).unwrap();

    assert_eq!(back.get("ref"), Some(&json!("nixos-unstable")));
    assert_eq!(back.get("revCount"), Some(&json!(42_i64)));
}

#[test]
fn public_is_written_only_when_set() {
    let mut node = LockedNode::new_github("o", "r", "abc", "sha256-z", 1700);
    assert_eq!(serde_json::to_value(&node).unwrap().get("public"), None);

    node.set_public();
    let back = LockedNode::from_value(serde_json::to_value(&node).unwrap()).unwrap();
    assert!(back.is_public());
}

/// fields a newer tack writes inside tack's own sub-objects come back out
/// as they went in, as a node's own do
#[test]
fn unknown_fields_inside_tacks_own_fields_survive_a_rewrite() {
    let raw = json!({
        "a": {
            "type": "github", "owner": "o", "repo": "r", "rev": "abc",
            "narHash": "sha256-z", "lastModified": 1_700_u64,
            "signedBy": { "signer": "s", "futureSig": [1_u64, "x"] },
            "archive": { "hash": "h", "outHash": "o", "futureArchive": true },
            "patched": {
                "path": "/nix/store/00000000000000000000000000000000-source",
                "narHash": "sha256-p",
                "patches": [{
                    "source": "patches/a/fix.patch", "file": "patches/a/fix.patch",
                    "sha256": "d", "futurePatch": { "k": "v" },
                }],
                "futurePatched": "p",
            },
        },
    });
    let lock = LockFile::parse(&raw.to_string()).unwrap();
    let back = rewritten(&lock);
    for pointer in [
        "/a/signedBy/futureSig",
        "/a/archive/futureArchive",
        "/a/patched/futurePatched",
        "/a/patched/patches/0/futurePatch",
    ] {
        assert_eq!(back.pointer(pointer), raw.pointer(pointer), "{pointer}");
    }
    assert_eq!(back, raw);
}

/// a signedBy this tack can't read counts as unsigned, but stays in the lock
/// until the pin's own signer is set again
#[test]
fn unreadable_signed_by_is_kept_until_replaced() {
    let raw = json!({
        "a": {
            "type": "github", "owner": "o", "repo": "r", "rev": "abc",
            "signedBy": { "signer": ["new", "shape"] },
        },
    });
    let mut lock = LockFile::parse(&raw.to_string()).unwrap();
    assert!(lock.signed_by("a").is_none());
    assert_eq!(rewritten(&lock), raw);

    assert!(lock.set_signed_by("a", None));
    assert_eq!(rewritten(&lock).pointer("/a/signedBy"), None);
}

fn rewritten(lock: &LockFile) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pins.lock.json");
    lock.save(&path).unwrap();
    serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap()
}

/// a `file` entry, as nix locks a `file:` url, is one tack reads and
/// rewrites, not an unrecognized one
#[test]
fn a_file_entry_is_a_lock_type_of_its_own() {
    let raw = json!({
        "empty": {
            "type": "file", "url": "file:///dev/null",
            "narHash": super::EMPTY_FILE_HASH,
        },
    });
    let lock = LockFile::parse(&raw.to_string()).unwrap();
    assert_eq!(lock.unknown_nodes().count(), 0);
    let node = lock.get("empty").unwrap();
    assert_eq!(node.kind(), "file");
    assert_eq!(node.hash(), Some(super::EMPTY_FILE_HASH));
    assert_eq!(rewritten(&lock), raw);
}
