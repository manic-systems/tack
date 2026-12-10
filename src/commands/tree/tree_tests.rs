// SPDX-License-Identifier: EUPL-1.2

use std::fs;

use serde_json::{
    Map,
    Value,
    json,
};

use super::*;

fn github(repo: &str) -> Value {
    json!({"type": "github", "owner": "o", "repo": repo, "rev": "abc"})
}

fn flake_lock(nodes: &Map<String, Value>) -> FlakeLock {
    let lock = json!({"version": 7_u8, "root": "root", "nodes": nodes});
    FlakeLock::parse(&lock.to_string()).unwrap()
}

fn walk(lock: &FlakeLock) -> (Vec<TreeInput>, bool) {
    let kept = BTreeSet::new();
    let wiring = Wiring {
        first:         BTreeMap::new(),
        deeper:        BTreeMap::new(),
        omitted:       BTreeSet::new(),
        kept:          &kept,
        self_followed: BTreeSet::new(),
    };
    let mut walk = Walk::new(lock, wiring);
    let inputs = walk.inputs(lock.root(), 0);
    (inputs, walk.truncated)
}

fn count(inputs: &[TreeInput]) -> usize {
    inputs.iter().map(|input| 1 + count(children(input))).sum()
}

fn children(input: &TreeInput) -> &[TreeInput] {
    if let TreeTarget::Locked { ref inputs, .. } = input.target {
        inputs
    } else {
        &[]
    }
}

#[test]
fn shared_nodes_list_their_inputs_once() {
    const LAYERS: usize = 40;
    let mut nodes = Map::new();
    nodes.insert("root".to_owned(), json!({"inputs": {"a": "n0", "b": "n0"}}));
    for layer in 0..LAYERS {
        let next = format!("n{}", layer + 1);
        let mut node = json!({"locked": github(&format!("r{layer}"))});
        if layer + 1 < LAYERS {
            node["inputs"] = json!({"a": next, "b": next});
        }
        nodes.insert(format!("n{layer}"), node);
    }

    let (inputs, truncated) = walk(&flake_lock(&nodes));

    assert!(!truncated);
    assert_eq!(count(&inputs), 2 * LAYERS);
    assert!(matches!(inputs[1].target, TreeTarget::Repeated(_)));
}

#[test]
fn cycles_stop_at_the_repeat() {
    let mut nodes = Map::new();
    nodes.insert("root".to_owned(), json!({"inputs": {"a": "a"}}));
    nodes.insert(
        "a".to_owned(),
        json!({"locked": github("a"), "inputs": {"b": "b"}}),
    );
    nodes.insert(
        "b".to_owned(),
        json!({"locked": github("b"), "inputs": {"a": "a"}}),
    );

    let (inputs, _) = walk(&flake_lock(&nodes));

    let first = children(&inputs[0]);
    let second = children(&first[0]);
    assert!(matches!(second[0].target, TreeTarget::Repeated(_)));
}

#[test]
fn deep_chains_are_cut_off() {
    let length = MAX_DEPTH * 4;
    let mut nodes = Map::new();
    nodes.insert("root".to_owned(), json!({"inputs": {"next": "n0"}}));
    for link in 0..length {
        let mut node = json!({"locked": github(&format!("r{link}"))});
        if link + 1 < length {
            node["inputs"] = json!({"next": format!("n{}", link + 1)});
        }
        nodes.insert(format!("n{link}"), node);
    }

    let (inputs, truncated) = walk(&flake_lock(&nodes));

    assert!(truncated);
    assert_eq!(count(&inputs), MAX_DEPTH);
}

#[test]
fn unknown_lock_types_stay_visible() {
    let mut nodes = Map::new();
    nodes.insert("root".to_owned(), json!({"inputs": {"src": "src"}}));
    nodes.insert(
        "src".to_owned(),
        json!({"locked": {"type": "sourcehut", "owner": "~o", "repo": "r"}}),
    );

    let (inputs, _) = walk(&flake_lock(&nodes));

    assert!(matches!(inputs[0].target, TreeTarget::Unknown(ref kind) if kind == "sourcehut"));
}

fn pin_named(name: &str) -> pins::Input {
    pins::Input {
        name:        name.to_owned(),
        url:         format!("github:o/{name}"),
        submodules:  false,
        pin_type:    PinType::Flake,
        unpack:      None,
        dir:         None,
        follows:     BTreeMap::new(),
        excludes:    BTreeSet::new(),
        omit_inputs: BTreeSet::new(),
        keep_inputs: BTreeSet::new(),
        signers:     Vec::new(),
        patches:     Vec::new(),
        tag:         None,
        group:       None,
        frozen:      None,
        build_fetch: None,
    }
}

fn find<'a>(inputs: &'a [TreeInput], name: &str) -> &'a TreeInput {
    inputs.iter().find(|input| input.name == name).unwrap()
}

/// a lock whose root has its own `dep` and a `mid` with one
fn dep_lock() -> FlakeLock {
    let mut nodes = Map::new();
    nodes.insert(
        "root".to_owned(),
        json!({"inputs": {"dep": "own", "mid": "mid"}}),
    );
    nodes.insert("own".to_owned(), json!({"locked": github("own")}));
    nodes.insert(
        "mid".to_owned(),
        json!({"locked": github("mid"), "inputs": {"dep": "target"}}),
    );
    nodes.insert("target".to_owned(), json!({"locked": github("target")}));
    flake_lock(&nodes)
}

fn wired(lock: &FlakeLock, target: &str) -> Vec<TreeInput> {
    let all_follow = BTreeMap::from([("dep".to_owned(), target.to_owned())]);
    let input = pin_named("p");
    let omit = BTreeSet::new();
    Walk::new(lock, Wiring::for_pin(&input, &all_follow, &omit)).inputs(lock.root(), 0)
}

fn follows(shown: &TreeInput, target: &str) -> bool {
    matches!(shown.target, TreeTarget::FollowsPin(ref pin) if pin == target)
}

#[test]
fn all_follow_onto_a_path_rewires_it_everywhere() {
    let lock = dep_lock();
    let inputs = wired(&lock, "p/mid/dep");

    // the target resolves without the rule, so its own path is rewired too
    assert!(follows(find(&inputs, "dep"), "p/mid/dep"));
    assert!(follows(
        find(children(find(&inputs, "mid")), "dep"),
        "p/mid/dep"
    ));
}

#[test]
fn all_follow_onto_a_pin_skips_its_own_inputs() {
    let lock = dep_lock();
    let inputs = wired(&lock, "p");

    assert!(matches!(
        find(&inputs, "dep").target,
        TreeTarget::Locked { .. }
    ));
    assert!(follows(find(children(find(&inputs, "mid")), "dep"), "p"));
}

fn pin(raw: &str) -> pins::Input {
    pins::PinsDoc::parse(raw)
        .unwrap()
        .inputs()
        .unwrap()
        .pop()
        .unwrap()
}

/// a flake.lock in `dir` whose one input `u` locks `github:o/<repo>`
fn write_flake_lock(dir: &Path, repo: &str) {
    let mut nodes = Map::new();
    nodes.insert("root".to_owned(), json!({"inputs": {"u": "u"}}));
    nodes.insert("u".to_owned(), json!({"locked": github(repo)}));
    let lock = json!({"version": 7_u8, "root": "root", "nodes": nodes});
    fs::create_dir_all(dir).unwrap();
    fs::write(dir.join("flake.lock"), lock.to_string()).unwrap();
}

fn tree_of(input: &pins::Input, raw_lock: &Value, tack_dir: &Path) -> (PinTree, Vec<String>) {
    let lock = LockFile::parse(&raw_lock.to_string()).unwrap();
    pin_tree(input, &BTreeMap::new(), &BTreeSet::new(), &lock, tack_dir)
}

fn urls(inputs: &[TreeInput]) -> Vec<&str> {
    inputs
        .iter()
        .filter_map(|input| {
            if let TreeTarget::Locked { ref source, .. } = input.target {
                Some(source.url.as_str())
            } else {
                None
            }
        })
        .collect()
}

/// the resolver reads a path pin's flake.lock from disk, relative to `.tack`
#[test]
fn path_pins_show_their_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    write_flake_lock(&tmp.path().join("c/sub"), "u");
    let input = pin("[inputs.c]\nurl = \"path:./c\"\ndir = \"sub\"\n");
    let lock = json!({"c": {"type": "path", "path": "../c"}});

    let tack_dir = tmp.path().join(".tack");
    fs::create_dir_all(&tack_dir).unwrap();
    let (tree, warnings) = tree_of(&input, &lock, &tack_dir);

    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(urls(&tree.inputs), ["github:o/u"]);
}

/// a patched pin shows its patched tree's flake.lock, as the resolver
/// evaluates it, and says so when it can only show the unpatched one
#[test]
fn patched_pins_show_their_patched_tree_or_say_why_not() {
    let tmp = tempfile::tempdir().unwrap();
    let tack_dir = tmp.path().join(".tack");
    fs::create_dir_all(&tack_dir).unwrap();
    write_flake_lock(&tmp.path().join("c"), "unpatched");
    write_flake_lock(&tmp.path().join("patched"), "patched");
    let input = pin("[inputs.c]\nurl = \"path:./c\"\npatches = [ \"c.patch\" ]\n");
    let patched = |path: &Path| {
        json!({"c": {
            "type": "path",
            "path": "../c",
            "patched": {"path": path, "narHash": "sha256-p", "patches": []},
        }})
    };

    let (built, quiet) = tree_of(&input, &patched(&tmp.path().join("patched")), &tack_dir);
    assert!(quiet.is_empty(), "{quiet:?}");
    assert_eq!(urls(&built.inputs), ["github:o/patched"]);

    let (unbuilt, warnings) = tree_of(&input, &patched(&tmp.path().join("gone")), &tack_dir);
    assert_eq!(urls(&unbuilt.inputs), ["github:o/unpatched"]);
    assert_eq!(warnings.len(), 1);
    assert!(warnings[0].contains("not in the nix store"), "{warnings:?}");
}

/// a flake in a directory of a source is another flake than its top, so
/// its url keeps the `dir` the resolver honours
#[test]
fn a_flake_in_a_directory_keeps_it_in_its_url() {
    let mut in_dir = github("u");
    in_dir["dir"] = json!("sub2");
    let mut nodes = Map::new();
    nodes.insert(
        "root".to_owned(),
        json!({"inputs": {"top": "top", "sub": "sub"}}),
    );
    nodes.insert("top".to_owned(), json!({"locked": github("u")}));
    nodes.insert("sub".to_owned(), json!({"locked": in_dir}));

    let (inputs, _) = walk(&flake_lock(&nodes));

    assert_eq!(urls(&inputs), ["github:o/u?dir=sub2", "github:o/u"]);
}

fn target_of<'a>(inputs: &'a [TreeInput], name: &str) -> &'a TreeTarget {
    &inputs
        .iter()
        .find(|input| input.name == name)
        .unwrap()
        .target
}

/// a lock follows path leads where the resolver wires it: a step a follow
/// rule rewires leads to that pin, an omitted one to nothing
#[test]
fn lock_follows_paths_are_shown_as_wired() {
    let mut nodes = Map::new();
    nodes.insert(
        "root".to_owned(),
        json!({"inputs": {"u": "u", "m": "m", "v": ["u"], "w": ["m", "x"], "y": ["m"]}}),
    );
    nodes.insert("u".to_owned(), json!({"locked": github("u")}));
    nodes.insert(
        "m".to_owned(),
        json!({"locked": github("m"), "inputs": {"x": "x"}}),
    );
    nodes.insert("x".to_owned(), json!({"locked": github("x")}));
    let lock = flake_lock(&nodes);
    let kept = BTreeSet::new();
    let wired = |omitted: &[&str]| {
        Wiring {
            first:         BTreeMap::from([("u", "b")]),
            deeper:        BTreeMap::from([("x", "c")]),
            omitted:       omitted.iter().map(|name| (*name).to_owned()).collect(),
            kept:          &kept,
            self_followed: BTreeSet::new(),
        }
    };

    let inputs = Walk::new(&lock, wired(&[])).inputs(lock.root(), 0);
    assert!(matches!(target_of(&inputs, "v"), TreeTarget::FollowsPin(pin) if pin == "b"));
    assert!(matches!(target_of(&inputs, "w"), TreeTarget::FollowsPin(pin) if pin == "c"));
    assert!(matches!(target_of(&inputs, "y"), TreeTarget::FollowsInput(path) if path == &["m"]));

    let omitting = Walk::new(&lock, wired(&["m"])).inputs(lock.root(), 0);
    assert!(matches!(target_of(&omitting, "y"), TreeTarget::Omitted));
}

/// a top-level follow into a pin's input reaches the pin a follow rule
/// rewires that input to
#[test]
fn top_level_follows_show_where_they_are_rewired_to() {
    let source = LockedSource {
        url:           "github:o/m".to_owned(),
        rev:           None,
        last_modified: None,
    };
    let pin = PinTree {
        name:   "a".to_owned(),
        group:  None,
        lock:   PinLock::Missing,
        inputs: vec![
            TreeInput {
                name:   "m".to_owned(),
                target: TreeTarget::FollowsPin("b".to_owned()),
            },
            TreeInput {
                name:   "n".to_owned(),
                target: TreeTarget::Locked {
                    source,
                    inputs: vec![],
                },
            },
        ],
    };
    let pins = [pin];

    assert_eq!(view::rewired_target(&pins, "a/m").as_deref(), Some("b"));
    assert_eq!(view::rewired_target(&pins, "a/m/x").as_deref(), Some("b/x"));
    assert_eq!(view::rewired_target(&pins, "a/n"), None);
    assert_eq!(view::rewired_target(&pins, "a"), None);
}

/// every input's url, depth first
fn all_urls(inputs: &[TreeInput]) -> Vec<String> {
    inputs
        .iter()
        .flat_map(|input| {
            let mut found = Vec::new();
            if let TreeTarget::Locked { ref source, .. } = input.target {
                found.push(source.url.clone());
            }
            found.extend(all_urls(children(input)));
            found
        })
        .collect()
}

fn relative(path: &str, parent: &[&str]) -> Value {
    json!({"locked": {"type": "path", "path": path}, "parent": parent})
}

/// nix locks a relative `path:` input relative to the flake its `parent`
/// names, and the resolver reads it there, in that flake's source: tree
/// shows it there, as a path from the flake holding the lock, and warns of
/// one whose `..` leaves the source, which the resolver refuses
#[test]
fn relative_paths_show_where_the_resolver_reads_them() {
    let tmp = tempfile::tempdir().unwrap();
    let mut nodes = Map::new();
    nodes.insert(
        "root".to_owned(),
        json!({"inputs": {"sub": "sub", "up": "up", "esc": "esc", "gh": "gh"}}),
    );
    nodes.insert(
        "sub".to_owned(),
        json!({
            "locked": {"type": "path", "path": "./sub"},
            "inputs": {"leaf": "leaf"},
        }),
    );
    nodes.insert("leaf".to_owned(), relative("./leaf", &["sub"]));
    // inside the source, though above the flake in `d`
    nodes.insert("up".to_owned(), relative("../shared", &[]));
    nodes.insert("esc".to_owned(), relative("../../escape", &[]));
    let mut in_gh = github("u");
    in_gh["dir"] = json!("nested");
    nodes.insert(
        "gh".to_owned(),
        json!({"locked": in_gh, "inputs": {"a": "a"}}),
    );
    nodes.insert("a".to_owned(), relative("./a", &["gh"]));
    let lock = json!({"version": 7_u8, "root": "root", "nodes": nodes});
    fs::create_dir_all(tmp.path().join("c/d")).unwrap();
    fs::write(tmp.path().join("c/d/flake.lock"), lock.to_string()).unwrap();
    let input = pin("[inputs.c]\nurl = \"path:./c\"\ndir = \"d\"\n");
    let tack_dir = tmp.path().join(".tack");
    fs::create_dir_all(&tack_dir).unwrap();

    let (tree, warnings) = tree_of(
        &input,
        &json!({"c": {"type": "path", "path": "../c"}}),
        &tack_dir,
    );

    assert_eq!(all_urls(&tree.inputs), [
        "path:../../escape",
        "github:o/u?dir=nested",
        "github:o/u?dir=nested/a",
        "path:./sub",
        "path:./sub/leaf",
        "path:../shared",
    ]);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with("c: flake.lock node 'esc' is path:../../escape, which leaves"),
        "{warnings:?}"
    );
}

#[test]
fn relative_paths_are_written_from_the_flakes_dir() {
    let parts = |path: &str| path.split('/').map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(relative_path("", &parts("sub/leaf")), "./sub/leaf");
    assert_eq!(relative_path("d", &parts("d/x")), "./x");
    assert_eq!(relative_path("d/e", &parts("d/y")), "../y");
    assert_eq!(relative_path("d", &[]), "..");
    assert_eq!(relative_path("d", &parts("d")), ".");
}
