// SPDX-License-Identifier: EUPL-1.2

use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    path::PathBuf,
};

use serde_json::{
    Value,
    json,
};

use super::{
    FlakeInput,
    import,
    is_indirect,
};
use crate::{
    commands::tests::nix_or_skip,
    pins::{
        Input,
        PinType,
    },
};

thread_local! {
    /// the flake registry `nix registry resolve` reads in a test, so it
    /// needs no network
    pub(super) static REGISTRY: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}

fn converted(raw: &Value) -> misstep::Result<Vec<Input>> {
    let inputs = serde_json::from_value::<BTreeMap<String, FlakeInput>>(raw.clone())?;
    import("", inputs)?.0.inputs()
}

/// a `dir` or `submodules` in an input's url becomes the pin's own field, as
/// Nix reads it, and the rest of the query stays in the url
#[test]
fn a_urls_dir_and_submodules_become_the_pins_fields() {
    let pins = converted(&json!({
        "mono": { "url": "git+file:///r/mono?dir=sub&ref=main" },
        "withsub": { "url": "git+file:///r/withsub?submodules=1", "flake": false },
        "gh": { "url": "github:o/r?dir=nested%2Fflake" },
        "attr": { "url": "github:o/r", "dir": "sub", "submodules": true },
    }))
    .unwrap();
    let pin = |name: &str| pins.iter().find(|pin| pin.name == name).unwrap();

    assert_eq!(pin("mono").url, "git+file:///r/mono?ref=main");
    assert_eq!(pin("mono").dir.as_deref(), Some("sub"));
    assert_eq!(pin("withsub").url, "git+file:///r/withsub");
    assert!(pin("withsub").submodules);
    assert_eq!(pin("gh").url, "github:o/r");
    assert_eq!(pin("gh").dir.as_deref(), Some("nested/flake"));
    assert_eq!(pin("attr").dir.as_deref(), Some("sub"));
    assert!(pin("attr").submodules);
}

/// an attribute and a url that disagree are refused rather than one picked
#[test]
fn a_dir_attribute_and_url_that_disagree_are_refused() {
    let err = converted(&json!({
        "mono": { "url": "github:o/r?dir=a", "dir": "b" },
    }))
    .unwrap_err();
    assert!(format!("{err}").contains("keep one"), "{err}");
}

/// a url of a type tack has no pins of is skipped, said why, rather than
/// imported as a pin no update can lock
#[test]
fn a_url_tack_cant_pin_is_skipped() {
    let pins = converted(&json!({
        "srht": { "url": "sourcehut:~o/r" },
        "hg": { "url": "hg+https://h/r" },
        "ok": { "url": "github:o/r" },
    }))
    .unwrap();
    let names = pins.iter().map(|pin| pin.name.as_str()).collect::<Vec<_>>();
    assert_eq!(names, ["ok"]);
}

#[test]
fn registry_names_are_told_from_urls_as_nix_tells_them() {
    for (url, indirect) in [
        ("nixpkgs", true),
        ("flake:nixpkgs", true),
        ("nixpkgs/nixos-24.05", true),
        ("github:o/r", false),
        ("./sub", false),
        ("/abs", false),
    ] {
        assert_eq!(is_indirect(url), indirect, "{url}");
    }
}

/// a registry name is pinned as the url the registry resolves it to, its
/// ref kept; one it can't resolve, or resolves to a url tack can't pin, is
/// skipped
#[test]
fn a_registry_name_is_pinned_as_what_it_resolves_to() {
    if !nix_or_skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let registry = tmp.path().join("registry.json");
    let entry = |id: &str, to: Value| json!({ "from": { "type": "indirect", "id": id }, "to": to });
    fs::write(
        &registry,
        json!({ "version": 2_u32, "flakes": [
            entry("tack-test-ind", json!({
                "type": "github", "owner": "example", "repo": "up", "ref": "main",
            })),
            entry("tack-test-srht", json!({ "type": "sourcehut", "owner": "~o", "repo": "r" })),
        ] })
        .to_string(),
    )
    .unwrap();
    REGISTRY.set(Some(registry));
    let pins = converted(&json!({
        "ind": { "url": "tack-test-ind" },
        "flk": { "url": "flake:tack-test-ind?dir=sub" },
        "srht": { "url": "tack-test-srht" },
        "none": { "url": "tack-test-none" },
    }))
    .unwrap();
    REGISTRY.set(None);
    let pin = |name: &str| pins.iter().find(|pin| pin.name == name);

    assert_eq!(pin("ind").unwrap().url, "github:example/up/main");
    assert_eq!(pin("flk").unwrap().url, "github:example/up/main");
    assert_eq!(pin("flk").unwrap().dir.as_deref(), Some("sub"));
    assert!(pin("srht").is_none());
    assert!(pin("none").is_none());
}

/// a `file://` input, as tack's own flake has, is imported as a fetch pin;
/// one left a flake, which nix can't evaluate either, is skipped
#[test]
fn a_file_input_is_imported_as_one_file() {
    let pins = converted(&json!({
        "empty": { "url": "file:///dev/null", "flake": false },
        "asflake": { "url": "file:///dev/null" },
    }))
    .unwrap();
    assert_eq!(pins.len(), 1);
    assert_eq!(pins[0].name, "empty");
    assert_eq!(pins[0].url, "file:///dev/null");
    assert_eq!(pins[0].pin_type, PinType::Fetch);
}

/// an input whose `dir` leaves its source, which pins.toml refuses, is
/// skipped, so convert writes no pins.toml tack can't load, and the other
/// inputs stay
#[test]
fn an_input_pins_toml_refuses_is_skipped() {
    let pins = converted(&json!({
        "out": { "url": "github:o/r?dir=../other" },
        "abs": { "url": "github:o/r", "dir": "/etc" },
        "fine": { "url": "github:o/r?dir=sub" },
    }))
    .unwrap();
    let names = pins.iter().map(|pin| pin.name.as_str()).collect::<Vec<_>>();
    assert_eq!(names, ["fine"]);
}
