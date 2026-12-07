// SPDX-License-Identifier: EUPL-1.2

use std::{
    fs,
    os::unix::fs::{
        PermissionsExt as _,
        symlink,
    },
    sync::{
        Arc,
        atomic::{
            AtomicBool,
            Ordering,
        },
    },
};

use serde_json::json;

use super::{
    FetchIdentity,
    fetch_pin,
    git,
    git_pin_from_checkout,
    has_tack,
    locked_file,
    read_in_tree,
};
use crate::{
    fetch::{
        report_line,
        test_server::answering,
    },
    lock::LockedNode,
    source::Source,
};

fn node(value: serde_json::Value) -> LockedNode {
    LockedNode::from_value(value).unwrap()
}

/// a path pin is locked as where it is, with one stat and no walk of its
/// tree: an unreadable dir deep inside doesn't fail it, and nothing in the
/// tree changes its identity
#[test]
fn path_pin_locks_where_it_is_without_walking_its_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let deep = tmp.path().join("a/b/c");
    fs::create_dir_all(deep.join("locked")).unwrap();
    fs::write(deep.join("f"), "hello").unwrap();
    fs::set_permissions(deep.join("locked"), fs::Permissions::from_mode(0o000)).unwrap();
    let path = tmp.path().to_string_lossy().into_owned();

    let absolute = Source::Path { path: path.clone() };
    let absolute_fetched = fetch_pin(&absolute, false, false);
    fs::set_permissions(deep.join("locked"), fs::Permissions::from_mode(0o755)).unwrap();
    let (absolute_locked, absolute_identity) = absolute_fetched.unwrap().into_parts();
    assert_eq!(absolute_locked.hash(), None);
    assert_eq!(absolute_identity, FetchIdentity::Path(path.clone()));
    let written = serde_json::to_value(&absolute_locked).unwrap();
    assert_eq!(written["type"], "path");
    assert_eq!(written["path"], path.as_str());
    assert!(written.get("treeEntries").is_none(), "{written}");
    assert_eq!(
        absolute_locked.resolved_identity().unwrap().into_string(),
        path
    );

    // a lock an older tack wrote with a walk's stamp still reads, as the
    // same path, and loses the stamp when it's saved
    let older = node(json!({
        "type": "path",
        "path": path,
        "lastModified": 1_700_i64,
        "mtimeNanos": 1_700_000_000_000_i64,
        "treeSize": 5_u64,
        "treeEntries": 4_u64,
    }));
    assert_eq!(older.resolved_identity().unwrap().into_string(), path);
    assert_eq!(
        serde_json::to_value(&older).unwrap(),
        json!({ "type": "path", "path": path, "lastModified": 1_700_i64 })
    );

    let relative = Source::Path {
        path: "../vendor/dep".to_owned(),
    };
    let relative_fetched = fetch_pin(&relative, false, false).unwrap();
    let (relative_locked, relative_identity) = relative_fetched.into_parts();
    assert_eq!(relative_locked.hash(), None);
    assert_eq!(
        relative_identity,
        FetchIdentity::Path("../vendor/dep".to_owned())
    );
}

#[test]
fn gitlab_git_url_checkout_stays_generic_git_lock() {
    let source = "git+https://gitlab.com/Group/Repo.git?ref=main&rev=abc1230000000000000000000000000000000000"
        .parse::<Source>()
        .unwrap();
    let fetched = git_pin_from_checkout(
        &source,
        git::PinCheckout {
            dir:           tempfile::tempdir().unwrap(),
            rev:           "abc1230000000000000000000000000000000000".to_owned(),
            nar_hash:      "sha256-n".to_owned(),
            last_modified: 1_700,
            refname:       "refs/heads/main".to_owned(),
        },
        true,
    )
    .unwrap();
    let (locked_node, identity) = fetched.into_parts();

    assert_eq!(
        locked_node,
        node(json!({
            "type": "git",
            "url": "https://gitlab.com/Group/Repo.git",
            "ref": "refs/heads/main",
            "rev": "abc1230000000000000000000000000000000000",
            "narHash": "sha256-n",
            "lastModified": 1_700_i64,
            "submodules": true
        }))
    );
    assert_eq!(
        identity,
        FetchIdentity::Rev("abc1230000000000000000000000000000000000".to_owned())
    );
}

fn git_node_at(url: &str) -> LockedNode {
    node(json!({
        "type": "git",
        "url": url,
        "rev": "1111111111111111111111111111111111111111",
        "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    }))
}

/// a raw-file 404 from a forge where nothing of the repo reads is no proof
/// the file is missing: the repo may be private, so git asks it, and here
/// it wants a login and says so, rather than the pin showing no inputs
#[test]
fn a_raw_miss_from_a_repo_nothing_reads_is_left_to_git() {
    let base = answering(|request| {
        request
            .contains("/raw/commit/")
            .then(|| ("404 Not Found", String::new()))
    });
    let err = locked_file(&git_node_at(&format!("{base}/repo.git")), "flake.lock").unwrap_err();
    let line = report_line(&err);
    assert!(
        line.contains("authentication required for localhost"),
        "{line}"
    );
}

/// a raw-file 404 is believed when the flake.nix beside it reads at the
/// same rev
#[test]
fn a_raw_miss_beside_a_file_that_reads_is_believed() {
    let base = answering(|request| {
        let path = request.split_whitespace().nth(1)?;
        path.contains("/raw/commit/").then(|| {
            if path.ends_with("/flake.nix") {
                ("200 OK", "{ outputs = _: { }; }".to_owned())
            } else {
                ("404 Not Found", String::new())
            }
        })
    });
    let found = locked_file(&git_node_at(&format!("{base}/repo.git")), "flake.lock");
    assert_eq!(found.unwrap(), None);
}

/// a symlinked flake.lock reads raw as its target's path, which isn't the
/// file: the tree is asked, which follows the link, rather than the path
/// being parsed as the lock
#[test]
fn a_raw_symlink_is_left_to_the_tree() {
    let base = answering(|request| {
        request
            .contains("/raw/commit/")
            .then(|| ("200 OK", "nix/flake.lock".to_owned()))
    });
    let found = locked_file(&git_node_at(&format!("{base}/repo.git")), "flake.lock");
    assert!(found.is_err(), "{found:?}");
}

/// raw files are a superproject's, so a pin with submodules is read from
/// its tree, never from them
#[test]
fn a_pin_with_submodules_reads_no_raw_file() {
    let raw_asked = Arc::new(AtomicBool::new(false));
    let asked = Arc::clone(&raw_asked);
    let base = answering(move |request| {
        request.contains("/raw/commit/").then(|| {
            asked.store(true, Ordering::SeqCst);
            ("200 OK", "{}".to_owned())
        })
    });
    let pin = node(json!({
        "type": "git",
        "url": format!("{base}/repo.git"),
        "rev": "1111111111111111111111111111111111111111",
        "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
        "submodules": true,
    }));
    let found = locked_file(&pin, "flake.lock");
    assert!(found.is_err(), "{found:?}");
    assert!(!raw_asked.load(Ordering::SeqCst));
}

/// an archive is refused a tree with a tack project only where the resolver
/// looks for one, at its root or under its dir, not anywhere in it
#[test]
fn has_tack_looks_at_the_root_and_the_dir_only() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir_all(root.join("tests/fixture/.tack")).unwrap();
    fs::write(root.join("tests/fixture/.tack/pins.toml"), "").unwrap();
    assert!(!has_tack(root, None));
    assert!(!has_tack(root, Some("sub")));
    assert!(has_tack(root, Some("tests/fixture")));
    fs::create_dir_all(root.join(".tack")).unwrap();
    fs::write(root.join(".tack/pins.toml"), "").unwrap();
    assert!(has_tack(root, None));
}

/// a tree on disk is read only inside it: a path or a symlink that leads
/// out is an error, as it would read a file of the user's, and a file or
/// tree that isn't there is none
#[test]
fn reads_stay_inside_their_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("sub/flake.lock"), "inside").unwrap();
    fs::write(tmp.path().join("flake.lock"), "outside").unwrap();
    symlink("../../flake.lock", tree.join("sub/out.lock")).unwrap();

    assert_eq!(
        read_in_tree(&tree, "sub/flake.lock").unwrap().as_deref(),
        Some("inside")
    );
    let out = read_in_tree(&tree, "../flake.lock").unwrap_err();
    assert!(out.to_string().contains("links outside its tree"), "{out}");
    read_in_tree(&tree, "sub/out.lock").unwrap_err();
    assert_eq!(read_in_tree(&tree, "flake.lock").unwrap(), None);
    assert_eq!(
        read_in_tree(&tmp.path().join("gone"), "flake.lock").unwrap(),
        None
    );
}
