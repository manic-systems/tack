// SPDX-License-Identifier: EUPL-1.2

use std::{
    collections::BTreeSet,
    fs,
    path::Path,
};

use super::{
    super::super::tree,
    FollowPolicy,
    InputDecision,
    OmitPolicy,
    ScanDocuments,
    ScanTarget,
    SourceRef,
    decide_input,
};
use crate::pins::{
    Input,
    PinType,
    PinsDoc,
    Side,
};

fn input(raw: &str) -> Input {
    PinsDoc::parse(raw)
        .unwrap()
        .inputs()
        .unwrap()
        .pop()
        .unwrap()
}

fn policies(
    raw: &str,
    omitted_names: &[&str],
    all_follow_entries: &[(&str, &str)],
) -> (OmitPolicy, FollowPolicy) {
    let input = input(raw);
    let omitted = omitted_names
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let all_follow = all_follow_entries
        .iter()
        .map(|&(name, target)| (name.to_owned(), target.to_owned()))
        .collect();
    (
        OmitPolicy::for_input(&omitted, &input),
        FollowPolicy::for_input(&all_follow, &input),
    )
}

fn scan_flake(raw: &str, omit: &OmitPolicy, follow: &FollowPolicy) -> super::ScanResult {
    ScanDocuments {
        flake_lock: Some(raw.to_owned()),
        tack_pins:  None,
        tack_lock:  None,
        tack_dir:   None,
    }
    .scan(&["top".to_owned()], omit, follow, PinType::Flake)
}

#[test]
fn omitted_edge_removes_exclusive_descendants() {
    let (omit, follow) = policies("[inputs.top]\nurl = \"github:o/top\"\n", &["drop"], &[]);
    let result = scan_flake(
        r#"{
            "root":"root",
            "nodes":{
                "root":{"inputs":{"drop":"drop"}},
                "drop":{"inputs":{"leaf":"leaf"},"locked":{"type":"github","owner":"o","repo":"drop","rev":"1"}},
                "leaf":{"locked":{"type":"github","owner":"o","repo":"leaf","rev":"2"}}
            }
        }"#,
        &omit,
        &follow,
    );

    assert!(result.findings.is_empty());
}

#[test]
fn shared_descendant_survives_retained_route() {
    let (omit, follow) = policies("[inputs.top]\nurl = \"github:o/top\"\n", &["drop"], &[]);
    let result = scan_flake(
        r#"{
            "root":"root",
            "nodes":{
                "root":{"inputs":{"drop":"drop","keep":"keep"}},
                "drop":{"inputs":{"shared":"shared"},"locked":{"type":"github","owner":"o","repo":"drop","rev":"1"}},
                "keep":{"inputs":{"shared":"shared"},"locked":{"type":"github","owner":"o","repo":"keep","rev":"2"}},
                "shared":{"locked":{"type":"github","owner":"o","repo":"shared","rev":"3"}}
            }
        }"#,
        &omit,
        &follow,
    );

    assert_eq!(
        result
            .findings
            .iter()
            .map(|finding| (finding.entry.path.clone(), finding.entry.name.clone()))
            .collect::<Vec<_>>(),
        vec![
            (vec!["top".to_owned()], "keep".to_owned()),
            (
                vec!["top".to_owned(), "keep".to_owned()],
                "shared".to_owned()
            ),
        ]
    );
}

#[test]
fn configured_follow_beats_omit_and_skips_original_subtree() {
    let (omit, follow) = policies(
        "[inputs.top]\nurl = \"github:o/top\"\nomit_inputs = [\"old\"]\n[inputs.top.follows]\nold \
         = \"replacement\"\n",
        &[],
        &[],
    );
    let result = scan_flake(
        r#"{
            "root":"root",
            "nodes":{
                "root":{"inputs":{"old":"old"}},
                "old":{"inputs":{"leaf":"leaf"},"locked":{"type":"github","owner":"o","repo":"old","rev":"1"}},
                "leaf":{"locked":{"type":"github","owner":"o","repo":"leaf","rev":"2"}}
            }
        }"#,
        &omit,
        &follow,
    );

    assert!(result.findings.is_empty());
    assert_eq!(result.followed.len(), 1);
    assert_eq!(result.followed[0].target, "replacement");
    assert_eq!(result.followed[0].path, ["top"]);
    assert_eq!(result.followed[0].name, "old");
    assert_eq!(result.followed[0].side, Side::Flake);
}

#[test]
fn per_pin_follow_is_level_local() {
    let (omit, follow) = policies(
        "[inputs.top]\nurl = \"github:o/top\"\n[inputs.top.follows]\nfoo = \"replacement\"\n",
        &[],
        &[],
    );
    let result = scan_flake(
        r#"{
            "root":"root",
            "nodes":{
                "root":{"inputs":{"carrier":"carrier","foo":"root-foo"}},
                "carrier":{"inputs":{"foo":"deep-foo"},"locked":{"type":"github","owner":"o","repo":"carrier","rev":"1"}},
                "root-foo":{"locked":{"type":"github","owner":"o","repo":"root-foo","rev":"2"}},
                "deep-foo":{"locked":{"type":"github","owner":"o","repo":"deep-foo","rev":"3"}}
            }
        }"#,
        &omit,
        &follow,
    );

    assert_eq!(result.followed.len(), 1);
    assert_eq!(result.followed[0].path, ["top"]);
    assert_eq!(result.followed[0].name, "foo");
    assert!(result.findings.iter().any(|finding| {
        finding.entry.name == "foo" && finding.entry.path == ["top", "carrier"]
    }));
}

#[test]
fn inherited_follow_is_immune_to_nested_exclusion() {
    let (omit, follow) = policies("[inputs.top]\nurl = \"github:o/top\"\n", &[], &[(
        "foo",
        "replacement",
    )]);
    let result = ScanDocuments {
        flake_lock: None,
        tack_pins:  Some(
            "[tack]\nrecomposable = true\n[inputs.child]\nurl = \
             \"github:o/child\"\nexclude_follow = [\"foo\"]\n"
                .to_owned(),
        ),
        tack_lock:  None,
        tack_dir:   None,
    }
    .scan(&["top".to_owned()], &omit, &follow, PinType::Fetch);

    let child = &result.transitive[0];
    assert!(matches!(
        decide_input(&child.omit, &child.follow, Side::Flake, "foo", false),
        InputDecision::Follow("replacement")
    ));
}

#[test]
fn unwired_pin_blocks_inherited_policy() {
    let (omit, follow) = policies("[inputs.top]\nurl = \"github:o/top\"\n", &["drop"], &[]);
    let docs = ScanDocuments {
        flake_lock: None,
        tack_pins:  Some("[inputs.drop]\nurl = \"github:o/drop\"\n".to_owned()),
        tack_lock:  None,
        tack_dir:   None,
    };

    for pin_type in [PinType::Flake, PinType::Fetch] {
        let unwired = docs.scan(&["top".to_owned()], &omit, &follow, pin_type);
        assert_eq!(unwired.findings.len(), 1, "{pin_type}");
    }
}

#[test]
fn consumer_keep_undoes_nested_omit() {
    let (omit, follow) = policies(
        "[inputs.top]\nurl = \"github:o/top\"\nkeep_inputs = [\"drop\"]\n",
        &[],
        &[],
    );
    let result = ScanDocuments {
        flake_lock: None,
        tack_pins:  Some(
            "[tack]\nrecomposable = true\n[omit_inputs]\nnames = [\"drop\"]\n[inputs.child]\nurl \
             = \"github:o/child\"\n"
                .to_owned(),
        ),
        tack_lock:  None,
        tack_dir:   None,
    }
    .scan(&["top".to_owned()], &omit, &follow, PinType::Fetch);

    let child = &result.transitive[0];
    assert!(matches!(
        decide_input(&child.omit, &child.follow, Side::Flake, "drop", true),
        InputDecision::Traverse
    ));
}

#[test]
fn nested_keep_cannot_undo_consumer_omit() {
    let (omit, follow) = policies("[inputs.top]\nurl = \"github:o/top\"\n", &["dep"], &[]);
    let result = ScanDocuments {
        flake_lock: None,
        tack_pins:  Some(
            "[tack]\nrecomposable = true\n[inputs.child]\nurl = \"github:o/child\"\nkeep_inputs = \
             [\"*\"]\n"
                .to_owned(),
        ),
        tack_lock:  None,
        tack_dir:   None,
    }
    .scan(&["top".to_owned()], &omit, &follow, PinType::Fetch);

    let child = &result.transitive[0];
    assert!(matches!(
        decide_input(&child.omit, &child.follow, Side::Flake, "dep", true),
        InputDecision::Omit
    ));
}

#[test]
fn level_rules_match_the_resolver() {
    let (omit, follow) = policies("[inputs.top]\nurl = \"github:o/top\"\n", &["x"], &[
        ("x", "top/x"),
        ("y", "top"),
        ("z", "top/x"),
    ]);

    // a rule onto a path applies on the pin's own level too, sharing the copy
    // the resolver resolves without the rule
    assert!(matches!(
        decide_input(&omit, &follow, Side::Flake, "x", true),
        InputDecision::Follow("top/x")
    ));
    // a rule onto the pin itself skips its own inputs, deeper ones follow it
    assert!(matches!(
        decide_input(&omit, &follow, Side::Flake, "y", true),
        InputDecision::Traverse
    ));
    assert!(matches!(
        decide_input(&omit, &follow, Side::Flake, "y", false),
        InputDecision::Follow("top")
    ));
    assert!(matches!(
        decide_input(&omit, &follow, Side::Flake, "z", true),
        InputDecision::Follow("top/x")
    ));
}

#[test]
fn input_followed_into_survives_omit() {
    let (omit, follow) = policies(
        "[inputs.top]\nurl = \"github:o/top\"\nexclude_follow = [\"x\"]\n",
        &["x"],
        &[("x", "top/x")],
    );

    assert!(matches!(
        decide_input(&omit, &follow, Side::Flake, "x", true),
        InputDecision::Traverse
    ));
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

fn revs(result: &super::ScanResult) -> Vec<String> {
    result
        .findings
        .iter()
        .filter_map(|finding| Some(finding.entry.identity.as_ref()?.value.clone()))
        .collect()
}

/// as the resolver does, a pin with a `dir` reads the flake.lock and `.tack`
/// in that directory, not the source's top
#[test]
fn a_pin_in_a_directory_scans_that_flake() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "flake.lock", &flake_lock_at("top"));
    write(
        tmp.path(),
        ".tack/pins.toml",
        "[inputs.top]\nurl = \"github:o/t\"\n",
    );
    write(tmp.path(), "sub/flake.lock", &flake_lock_at("sub"));
    write(
        tmp.path(),
        "sub/.tack/pins.toml",
        "[inputs.sub]\nurl = \"github:o/s\"\n",
    );
    let (omit, follow) = policies("[inputs.e]\nurl = \"github:o/e\"\n", &[], &[]);

    let result = ScanDocuments::from_tree(tmp.path(), Some("sub")).scan(
        &["e".to_owned()],
        &omit,
        &follow,
        PinType::Flake,
    );

    assert_eq!(revs(&result), ["sub"]);
    let names = result
        .findings
        .iter()
        .map(|finding| finding.entry.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(names, ["u", "sub"]);
}

#[test]
fn scans_of_two_directories_of_a_source_are_cached_apart() {
    let target = |dir: Option<&str>| {
        ScanTarget {
            path:       vec!["e".to_owned()],
            source:     SourceRef::Url("github:o/e".to_owned()),
            submodules: false,
            dir:        dir.map(str::to_owned),
            pin_type:   PinType::Flake,
            omit:       OmitPolicy::default(),
            follow:     FollowPolicy::default(),
            ancestors:  BTreeSet::new(),
        }
    };
    assert_ne!(target(None).key(), target(Some("sub")).key());
}

/// a tree on disk (a patched tree, a path pin) is read in place, and a
/// relative path pin of its `.tack` is relative to that `.tack`, as the
/// resolver reads it
#[test]
fn trees_on_disk_are_scanned_in_place() {
    let tmp = tempfile::tempdir().unwrap();
    write(tmp.path(), "sub/flake.lock", &flake_lock_at("local"));
    write(
        tmp.path(),
        "sub/.tack/pins.toml",
        "[inputs.x]\nurl = \"path:../x\"\n",
    );
    write(
        tmp.path(),
        "sub/.tack/pins.lock.json",
        r#"{"x": {"type": "path", "path": "../x"}}"#,
    );
    let (omit, follow) = policies("[inputs.e]\nurl = \"github:o/e\"\n", &[], &[]);
    let target = ScanTarget {
        path:       vec!["e".to_owned()],
        source:     SourceRef::Dir(tmp.path().to_owned()),
        submodules: false,
        dir:        Some("sub".to_owned()),
        pin_type:   PinType::Flake,
        omit:       omit.clone(),
        follow:     follow.clone(),
        ancestors:  BTreeSet::new(),
    };

    let loaded = target.load_documents().unwrap();
    let result = loaded
        .documents
        .scan(&["e".to_owned()], &omit, &follow, PinType::Flake);

    // a relative path pin is a directory of this project, no source to
    // compare with another's, though it is still scanned
    assert_eq!(revs(&result), ["local"]);
    let nested = tmp.path().join("sub/.tack/../x");
    assert!(matches!(
        result.transitive[0].source,
        SourceRef::Dir(ref root) if *root == nested
    ));
}

/// dedup walks a flake.lock as deep as tree shows it
#[test]
fn deep_chains_stop_where_tree_stops() {
    let length = tree::MAX_DEPTH * 2;
    let mut nodes = vec![r#""root":{"inputs":{"next":"n0"}}"#.to_owned()];
    for link in 0..length {
        let inputs = if link + 1 < length {
            format!(r#","inputs":{{"next":"n{}"}}"#, link + 1)
        } else {
            String::new()
        };
        nodes.push(format!(
            r#""n{link}":{{"locked":{{"type":"github","owner":"o","repo":"r{link}","rev":"{link}"}}{inputs}}}"#
        ));
    }
    let raw = format!(r#"{{"root":"root","nodes":{{{}}}}}"#, nodes.join(","));
    let (omit, follow) = policies("[inputs.top]\nurl = \"github:o/top\"\n", &[], &[]);

    let result = scan_flake(&raw, &omit, &follow);

    assert_eq!(result.findings.len(), tree::MAX_DEPTH);
    assert_eq!(result.diagnostics.len(), 1);
}
