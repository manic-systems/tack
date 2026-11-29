use std::{
    collections::{
        BTreeMap,
        BTreeSet,
    },
    fs,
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

fn add_top_follow_to(target: &str) -> String {
    let tmp = tempfile::tempdir().unwrap();
    let project = Project::at(tmp.path().to_path_buf());
    fs::write(
        project.pins_path(),
        "[inputs.upstream]\nurl = \"github:example/upstream\"\n",
    )
    .unwrap();
    let old = resolver::RESOLVER_NIX.replacen(&format!(" {}", resolver::TACK_FOLLOWS), "", 1);
    fs::write(project.resolver_path(), old).unwrap();
    add(&project, &AddArgs {
        name:       "nixpkgs".to_owned(),
        url:        None,
        pin_type:   None,
        unpack:     None,
        dir:        None,
        submodules: false,
        follows:    vec![(target.to_owned(), target.to_owned())],
        template:   None,
        tags_from:  None,
    })
    .unwrap();
    fs::read_to_string(project.resolver_path()).unwrap()
}

#[test]
fn top_follow_path_refreshes_a_managed_resolver() {
    assert_eq!(
        add_top_follow_to("upstream/nixpkgs"),
        resolver::RESOLVER_NIX
    );
}

#[test]
fn top_follow_of_a_whole_pin_leaves_the_resolver_alone() {
    assert_ne!(add_top_follow_to("upstream"), resolver::RESOLVER_NIX);
}
