use std::{
    collections::{
        BTreeMap,
        BTreeSet,
    },
    fs,
    path::Path,
    process::{
        Command,
        Stdio,
    },
};

use super::*;
use crate::{
    pins::PinType,
    resolver,
};

fn inputs(names: &[&str]) -> Vec<pins::Input> {
    names
        .iter()
        .map(|name| {
            pins::Input {
                name:        (*name).to_owned(),
                url:         format!("github:owner/{name}"),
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
        })
        .collect()
}

fn selected(inputs: &[pins::Input], pick: &[&str], skip: &[&str]) -> Vec<String> {
    let names = pick.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let exclude = skip.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    select(&pins::PinsDoc::parse("").unwrap(), inputs, Selection {
        names:   &names,
        exclude: &exclude,
    })
    .unwrap()
    .iter()
    .map(|input| input.name.clone())
    .collect()
}

#[test]
fn exclude_drops_pins_from_an_unnamed_update() {
    let all = inputs(&["nixpkgs", "home-manager", "nixvim"]);
    assert_eq!(selected(&all, &[], &["home-manager"]), [
        "nixpkgs", "nixvim"
    ]);
}

#[test]
fn exclude_outranks_a_pin_named_on_the_same_run() {
    let all = inputs(&["nixpkgs", "home-manager"]);
    assert_eq!(
        selected(&all, &["nixpkgs"], &["nixpkgs"]),
        Vec::<String>::new()
    );
    assert_eq!(
        selected(&all, &["nixpkgs", "home-manager"], &["nixpkgs"]),
        ["home-manager"]
    );
}

const UPSTREAM_PINS: &str = "[inputs.upstream]\nurl = \"github:example/upstream\"\n";

/// `tack add nixpkgs --follows target` in a project whose managed resolver
/// lacks `missing`: the add's result, and the resolver and pins.toml after
fn add_top_follow_to(target: &str, missing: &str) -> (Result<()>, String, String) {
    let tmp = tempfile::tempdir().unwrap();
    let project = Project::at(tmp.path().to_path_buf());
    fs::write(project.pins_path(), UPSTREAM_PINS).unwrap();
    let old = resolver::RESOLVER_NIX.replacen(&format!(" {missing}"), "", 1);
    fs::write(project.resolver_path(), &old).unwrap();
    let added = add(&project, &AddArgs {
        name:       "nixpkgs".to_owned(),
        url:        None,
        pin_type:   None,
        unpack:     None,
        dir:        None,
        submodules: false,
        follows:    vec![(target.to_owned(), target.to_owned())],
        template:   None,
        tags_from:  None,
    });
    let resolver = fs::read_to_string(project.resolver_path()).unwrap();
    assert_eq!(resolver, old, "the resolver was rewritten");
    (
        added,
        resolver,
        fs::read_to_string(project.pins_path()).unwrap(),
    )
}

/// walking a follows path into tack pins is a feature an older resolver can
/// ignore, so the add goes ahead and leaves the resolver as it is
#[test]
fn top_follow_path_leaves_a_managed_resolver_alone() {
    let (added, _, pins) = add_top_follow_to("upstream/nixpkgs", resolver::TACK_FOLLOWS);
    added.unwrap();
    assert!(pins.contains("upstream/nixpkgs"), "{pins}");
}

/// a managed resolver without a feature the add needs isn't rewritten:
/// the add refuses, saying to run `tack init --resolver`, and writes
/// nothing
#[test]
fn a_resolver_without_a_needed_feature_refuses_the_add() {
    let (added, _, pins) = add_top_follow_to("upstream", resolver::TOP_FOLLOWS);
    let said = added.unwrap_err().to_string();
    assert!(said.contains("'nixpkgs' uses topFollows"), "{said}");
    assert!(said.contains("`tack init --resolver`"), "{said}");
    assert_eq!(pins, UPSTREAM_PINS);
}

/// whether nix runs here, as it doesn't in the nix build sandbox, where a
/// test that needs it is skipped
pub(super) fn nix_or_skip() -> bool {
    let found = Command::new("nix")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !found {
        eprintln!("skipping: nix isn't on PATH, as in the nix build sandbox");
    }
    found
}

/// whether git runs here, for a test that makes its fixtures with it
pub(super) fn git_or_skip() -> bool {
    let found = Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|out| out.status.success());
    if !found {
        eprintln!("skipping: git isn't on PATH");
    }
    found
}

/// git in `dir`, kept from the user's and the system's git config
pub(super) fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}
