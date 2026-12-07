// SPDX-License-Identifier: EUPL-1.2

use std::fs;

use super::{
    add,
    url_fields,
};
use crate::{
    cli::AddArgs,
    pins::PinType,
    project::Project,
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

/// an add whose locking fails is an error and keeps nothing, so adding it
/// again with a fixed url works
#[test]
fn an_add_that_cant_lock_fails_and_keeps_no_pin() {
    let tmp = tempfile::tempdir().unwrap();
    let project = Project::at(tmp.path().join(".tack"));
    fs::create_dir_all(project.dir()).unwrap();
    fs::write(project.pins_path(), "").unwrap();
    fs::write(project.lock_path(), "{}\n").unwrap();
    let missing = tmp.path().join("missing");

    for url in [
        format!("git+file://{}", missing.display()),
        "sourcehut:~o/r".to_owned(),
    ] {
        let err = add(&project, &add_args("bad", &url)).unwrap_err();
        assert!(format!("{err}").contains("can't lock bad"), "{err}");
        assert_eq!(fs::read_to_string(project.pins_path()).unwrap(), "");
        assert_eq!(fs::read_to_string(project.lock_path()).unwrap(), "{}\n");
    }
}

/// `tack add` takes a flake url's `dir` and `submodules` into the pin's
/// fields, as convert does, but leaves a fixed pin's download url whole
#[test]
fn add_takes_dir_and_submodules_out_of_a_flake_url() {
    let args = add_args("q", "git+file:///r/mono?dir=sub&submodules=1");
    assert_eq!(
        url_fields(
            &args,
            PinType::Flake,
            "git+file:///r/mono?dir=sub&submodules=1"
        )
        .unwrap(),
        (
            "git+file:///r/mono".to_owned(),
            Some("sub".to_owned()),
            true
        )
    );
    let fixed = "https://h/f?dir=x";
    assert_eq!(
        url_fields(&add_args("f", fixed), PinType::Fixed, fixed).unwrap(),
        (fixed.to_owned(), None, false)
    );
    let mut clash = add_args("q", "github:o/r?dir=a");
    clash.dir = Some("b".to_owned());
    let err = url_fields(&clash, PinType::Flake, "github:o/r?dir=a").unwrap_err();
    assert!(format!("{err}").contains("keep one"), "{err}");
}
