// SPDX-License-Identifier: EUPL-1.2

use std::fs;

use super::init_in;
use crate::{
    commands::InitRequest,
    project::Project,
};

/// an `init --convert` whose flake.nix doesn't evaluate (or that can't run
/// nix at all) fails before it writes anything, so it can run again once
/// flake.nix is fixed
#[test]
fn a_failed_convert_leaves_no_project() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::write(
        dir.join("flake.nix"),
        "{ inputs.a.url = throw \"boom\"; outputs = _: { }; }\n",
    )
    .unwrap();
    let project = Project::at(dir.join(".tack"));
    let request = InitRequest {
        force:    false,
        resolver: false,
        flake:    false,
        convert:  true,
    };

    assert!(init_in(&project, request, dir).is_err());
    assert!(!project.dir().exists());
}
