// SPDX-License-Identifier: EUPL-1.2

use std::collections::BTreeMap;

use serde_json::{
    Value,
    json,
};

use super::{
    FlakeInput,
    import,
};
use crate::pins::Input;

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
