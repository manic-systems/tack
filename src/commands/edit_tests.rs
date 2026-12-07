// SPDX-License-Identifier: EUPL-1.2

use std::fs;

use super::add;
use crate::{
    cli::AddArgs,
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
