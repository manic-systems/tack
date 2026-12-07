// SPDX-License-Identifier: EUPL-1.2

//! what one area of tack writes, another reads: a pin `add` locks as tree,
//! dedup and the resolver see it, a flake.lock as tree and dedup read it,
//! and a broken pins.toml as every command reports it

use std::{
    fs,
    path::Path,
    process::Command,
};

use serde_json::{
    Value,
    json,
};

use super::{
    Selection,
    add,
    dedup_report,
    tests::{
        git,
        git_or_skip,
        nix_or_skip,
    },
    tree,
};
use crate::{
    cli::AddArgs,
    fetch::report_line,
    lock::LockedNode,
    pins::PinType,
    project::Project,
    render,
    report::{
        PinLock,
        PinTree,
        TreeInput,
        TreeReport,
        TreeTarget,
    },
    resolver::RESOLVER_NIX,
};

fn add_args(name: &str, url: &str) -> AddArgs {
    AddArgs {
        name:       name.to_owned(),
        url:        Some(url.to_owned()),
        pin_type:   None,
        unpack:     None,
        dir:        None,
        submodules: false,
        follows:    Vec::new(),
        template:   None,
        tags_from:  None,
    }
}

/// a project in `root/.tack` with no pins yet, and the bundled resolver
fn new_project(root: &Path) -> Project {
    let project = Project::at(root.join(".tack"));
    fs::create_dir_all(project.dir()).unwrap();
    fs::write(project.pins_path(), "").unwrap();
    fs::write(project.lock_path(), "{}\n").unwrap();
    fs::write(project.resolver_path(), RESOLVER_NIX).unwrap();
    project
}

fn every_pin(project: &Project) -> TreeReport {
    tree(project, Selection::new(&[], &[])).unwrap()
}

fn shown<'a>(report: &'a TreeReport, name: &str) -> &'a PinTree {
    report.pins.iter().find(|pin| pin.name == name).unwrap()
}

fn locked_url(pin: &PinTree) -> &str {
    match pin.lock {
        PinLock::Locked(ref source) => source.url.as_str(),
        PinLock::Missing | PinLock::Unknown(_) => "",
    }
}

/// the url and rev each input shows, and its own inputs', depth first
fn sources(inputs: &[TreeInput]) -> Vec<(String, Option<String>)> {
    inputs
        .iter()
        .flat_map(|input| {
            let TreeTarget::Locked {
                ref source,
                inputs: ref children,
            } = input.target
            else {
                return Vec::new();
            };
            let mut found = vec![(source.url.clone(), source.rev.clone())];
            found.extend(sources(children));
            found
        })
        .collect()
}

/// a flake.lock whose root has `inputs`, each name to its node's `locked`
fn flake_lock(inputs: &[(&str, Value)]) -> String {
    let mut nodes = serde_json::Map::new();
    let names = inputs
        .iter()
        .map(|&(name, _)| (name.to_owned(), json!(name)))
        .collect::<serde_json::Map<_, _>>();
    nodes.insert("root".to_owned(), json!({ "inputs": names }));
    for &(name, ref locked) in inputs {
        nodes.insert(name.to_owned(), json!({ "locked": locked }));
    }
    json!({"nodes": nodes, "root": "root", "version": 7}).to_string()
}

/// the commit git has checked out in `dir`
fn head_of(dir: &Path) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// a nix command with a throwaway home, so it reads no config or
/// credential of the user's
fn nix(home: &Path, program: &str, args: &[&str]) -> String {
    let out = Command::new(program)
        .args(args)
        .env("HOME", home)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{program} {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// `tack add --fetch` of a `file://` url locks nix's `file` type (C4), which
/// tree shows, dedup passes over and the resolver evaluates (R6): the empty
/// file flakes use as a placeholder, and a real one in the store
#[test]
fn an_added_file_pin_shows_scans_and_evaluates() {
    if !nix_or_skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let project = new_project(&root);
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let marker = root.join("marker");
    fs::write(&marker, "a real file\n").unwrap();
    let stored = format!(
        "file://{}",
        nix(&home, "nix-store", &["--add", marker.to_str().unwrap()])
    );

    for (name, url) in [("empty", "file:///dev/null"), ("marker", stored.as_str())] {
        let mut args = add_args(name, url);
        args.pin_type = Some(PinType::Fetch);
        add(&project, &args).unwrap();
        let lock = project.load_lock().unwrap();
        assert!(
            matches!(lock.get(name), Some(&LockedNode::File { url: ref locked, .. }) if locked == url),
            "{name}: {:?}",
            lock.get(name)
        );
    }

    let report = every_pin(&project);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    assert_eq!(locked_url(shown(&report, "empty")), "file:///dev/null");
    assert_eq!(locked_url(shown(&report, "marker")), stored);
    let dedup = dedup_report(&project).unwrap();
    assert!(dedup.groups.is_empty(), "{dedup:?}");

    let pins = project.dir().display().to_string();
    let read = nix(&home, "nix-instantiate", &[
        "--eval",
        "--strict",
        "--read-write-mode",
        "--expr",
        &format!(
            "let pins = import {pins} {{ }}; in [ (builtins.readFile pins.empty) \
             (builtins.readFile pins.marker) ]"
        ),
    ]);
    assert_eq!(read, r#"[ "" "a real file\n" ]"#);
}

/// a pin `add` takes a `?dir=` out of (C3a) is the flake in that directory:
/// tree reads its flake.lock and shows the pin with the `dir` in its url
/// (T3), and dedup scans that flake.lock, not the source's top one (D1a)
#[test]
fn a_pin_added_with_a_dir_is_read_in_it() {
    if !nix_or_skip() || !git_or_skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let project = new_project(&root);

    // `u`, at two commits, which the top flake and the one in `sub` lock apart
    let dep = root.join("u");
    fs::create_dir_all(&dep).unwrap();
    git(&dep, &["init", "-q", "-b", "main"]);
    git(&dep, &["commit", "-q", "--allow-empty", "-m", "one"]);
    let older = head_of(&dep);
    git(&dep, &["commit", "-q", "--allow-empty", "-m", "two"]);
    let newer = head_of(&dep);
    let dep_at =
        |rev: &str| json!({"type": "git", "url": format!("file://{}", dep.display()), "rev": rev});

    let up = root.join("up");
    fs::create_dir_all(up.join("sub")).unwrap();
    git(&up, &["init", "-q", "-b", "main"]);
    for (dir, rev) in [(up.clone(), &newer), (up.join("sub"), &older)] {
        fs::write(dir.join("flake.nix"), "{ outputs = _: { }; }\n").unwrap();
        fs::write(dir.join("flake.lock"), flake_lock(&[("u", dep_at(rev))])).unwrap();
    }
    git(&up, &["add", "-A"]);
    git(&up, &["commit", "-q", "-m", "init"]);

    let url = format!("git+file://{}", up.display());
    add(&project, &add_args("insub", &format!("{url}?dir=sub"))).unwrap();
    add(&project, &add_args("attop", &url)).unwrap();
    let inputs = project.load_pins().unwrap().inputs().unwrap();
    assert_eq!(inputs[0].url, url);
    assert_eq!(inputs[0].dir.as_deref(), Some("sub"));

    let report = every_pin(&project);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let insub = shown(&report, "insub");
    assert_eq!(locked_url(insub), format!("{url}?dir=sub"));
    let dep_url = format!("git+file://{}", dep.display());
    assert_eq!(sources(&insub.inputs), [(
        dep_url.clone(),
        Some(render::short(&older))
    )]);
    assert_eq!(sources(&shown(&report, "attop").inputs), [(
        dep_url,
        Some(render::short(&newer))
    )]);

    let dedup = dedup_report(&project).unwrap();
    let scanned = dedup
        .groups
        .iter()
        .flat_map(|group| &group.revs)
        .flat_map(|rev| {
            rev.names.iter().flat_map(move |name| {
                name.sources
                    .iter()
                    .map(move |path| (path.join("/"), rev.rev.clone()))
            })
        })
        .collect::<Vec<_>>();
    assert!(scanned.contains(&("insub".to_owned(), older)), "{dedup:?}");
    assert!(scanned.contains(&("attop".to_owned(), newer)), "{dedup:?}");
}

/// nix locks a relative `path:` input relative to the flake that has it,
/// as the resolver resolves it (R5): tree shows such a flake.lock's inputs
/// and dedup scans it, without either reading it as another pin's
#[test]
fn a_flake_lock_with_relative_paths_shows_and_scans() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let project = new_project(&root);
    for name in ["one", "two"] {
        let flake = root.join(name);
        fs::create_dir_all(flake.join("sub")).unwrap();
        fs::write(
            flake.join("flake.lock"),
            flake_lock(&[("sub", json!({"type": "path", "path": "./sub"}))]),
        )
        .unwrap();
    }
    fs::write(
        project.pins_path(),
        "[inputs.one]\nurl = \"path:../one\"\n\n[inputs.two]\nurl = \"path:../two\"\n",
    )
    .unwrap();
    fs::write(
        project.lock_path(),
        json!({
            "one": {"type": "path", "path": "../one"},
            "two": {"type": "path", "path": "../two"},
        })
        .to_string(),
    )
    .unwrap();

    let report = every_pin(&project);
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    for name in ["one", "two"] {
        assert_eq!(sources(&shown(&report, name).inputs), [(
            "path:./sub".to_owned(),
            None
        )]);
    }
    // each `./sub` is its own flake's, so neither is the other's duplicate
    let dedup = dedup_report(&project).unwrap();
    assert!(dedup.groups.is_empty(), "{dedup:?}");
    assert!(dedup.follows.pin.is_empty(), "{dedup:?}");
    assert!(dedup.follows.auto.is_empty(), "{dedup:?}");
}

/// a broken pins.toml reads, from every command, as the line and column
/// TOML stopped at (C12), in one line (F9)
#[test]
fn a_broken_pins_toml_says_where_from_every_command() {
    let tmp = tempfile::tempdir().unwrap();
    let project = new_project(tmp.path());
    fs::write(project.pins_path(), "[inputs]\nx = [\n").unwrap();

    let errors = [
        add(&project, &add_args("y", "github:o/y")).unwrap_err(),
        tree(&project, Selection::new(&[], &[])).unwrap_err(),
        dedup_report(&project).unwrap_err(),
    ];
    for err in errors {
        let line = report_line(&err);
        assert!(
            line.contains("TOML parse error at line 2, column 6"),
            "{line}"
        );
        assert!(!line.contains('\n'), "{line}");
    }
}

/// a relative `path` is a directory of the flake or project that holds it,
/// so `up`'s `path:../x`s are other directories than the project's own
/// `path:../X`: dedup takes neither for a copy of the other, nor suggests
/// one follow the other
#[test]
fn relative_paths_of_different_flakes_are_no_duplicates() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let project = new_project(&root);
    // the project's own `X`, at root/X, which a case-folding grouping took for
    // the `x`s of `up`
    fs::create_dir_all(root.join("X")).unwrap();
    // `up`, whose flake and tack project each have an `x` of their own
    let up = root.join("up");
    fs::create_dir_all(up.join(".tack")).unwrap();
    fs::write(
        up.join("flake.lock"),
        flake_lock(&[("x", json!({"type": "path", "path": "../x"}))]),
    )
    .unwrap();
    fs::write(
        up.join(".tack/pins.toml"),
        "[inputs.x]\nurl = \"path:../x\"\n",
    )
    .unwrap();
    fs::write(
        up.join(".tack/pins.lock.json"),
        json!({"x": {"type": "path", "path": "../x"}}).to_string(),
    )
    .unwrap();
    fs::write(
        project.pins_path(),
        "[inputs.x]\nurl = \"path:../X\"\ntype = \"fetch\"\n\n[inputs.up]\nurl = \"path:../up\"\n",
    )
    .unwrap();
    fs::write(
        project.lock_path(),
        json!({
            "x": {"type": "path", "path": "../X"},
            "up": {"type": "path", "path": "../up"},
        })
        .to_string(),
    )
    .unwrap();

    let dedup = dedup_report(&project).unwrap();
    assert!(dedup.groups.is_empty(), "{dedup:?}");
    assert!(dedup.follows.pin.is_empty(), "{dedup:?}");
    assert!(dedup.follows.auto.is_empty(), "{dedup:?}");
}

/// a `file` pin (C4) needs a resolver that reads it (R6): with a managed
/// resolver from before that, `tack add --fetch` refuses, saying to run
/// `tack init --resolver`, and leaves pins.toml, the lock and the resolver
/// as they were
#[test]
fn a_file_pin_is_refused_by_an_older_resolver() {
    if !nix_or_skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let project = new_project(&tmp.path().canonicalize().unwrap());
    let old = RESOLVER_NIX.replacen(" fileType", "", 1);
    fs::write(project.resolver_path(), &old).unwrap();
    let mut args = add_args("empty", "file:///dev/null");
    args.pin_type = Some(PinType::Fetch);

    let said = report_line(&add(&project, &args).unwrap_err());

    assert!(said.contains("'empty' uses fileType"), "{said}");
    assert!(said.contains("`tack init --resolver`"), "{said}");
    assert_eq!(fs::read_to_string(project.pins_path()).unwrap(), "");
    assert_eq!(fs::read_to_string(project.lock_path()).unwrap(), "{}\n");
    assert_eq!(fs::read_to_string(project.resolver_path()).unwrap(), old);
}
