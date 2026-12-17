// SPDX-License-Identifier: EUPL-1.2

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    process::Command,
};

use super::{
    add,
    url_fields,
};
use crate::{
    cli::AddArgs,
    commands::tests::nix_or_skip,
    lock::{
        EMPTY_FILE_HASH,
        LockedNode,
    },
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

/// `tack add --fetch` of a `file://` url locks it as nix locks a `file`
/// input, and a flake pin of one is refused, as it has no flake.nix
#[test]
fn an_added_file_is_locked_as_nix_locks_it() {
    if !nix_or_skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let project = Project::at(tmp.path().join(".tack"));
    fs::create_dir_all(project.dir()).unwrap();
    fs::write(project.pins_path(), "").unwrap();
    fs::write(project.lock_path(), "{}\n").unwrap();

    let flake = add(&project, &add_args("empty", "file:///dev/null")).unwrap_err();
    assert!(format!("{flake}").contains("no flake.nix"), "{flake}");

    let mut args = add_args("empty", "file:///dev/null");
    args.pin_type = Some(PinType::Fetch);
    add(&project, &args).unwrap();
    let lock = project.load_lock().unwrap();
    assert_eq!(lock.get("empty").unwrap(), &LockedNode::File {
        url:           "file:///dev/null".to_owned(),
        nar_hash:      Some(EMPTY_FILE_HASH.to_owned()),
        last_modified: None,
        extra:         BTreeMap::new(),
    });
    let inputs = project.load_pins().unwrap().inputs().unwrap();
    assert_eq!(inputs[0].url, "file:///dev/null");
}

/// a flake that sets `inputs.self.submodules = true` is locked with its
/// submodules, as nix fetches it, though the pin doesn't ask for them; one
/// that doesn't is locked without
#[test]
fn a_flake_wanting_its_submodules_is_locked_with_them() {
    if !nix_or_skip() || !git_or_skip() {
        return;
    }
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let sub = base.join("sub");
    fs::create_dir_all(&sub).unwrap();
    git(&sub, &["init", "-q", "-b", "main"]);
    fs::write(sub.join("file"), "in the submodule\n").unwrap();
    git(&sub, &["add", "-A"]);
    git(&sub, &["commit", "-qm", "init"]);
    let project = Project::at(base.join("proj/.tack"));
    fs::create_dir_all(project.dir()).unwrap();
    fs::write(project.pins_path(), "").unwrap();
    fs::write(project.lock_path(), "{}\n").unwrap();

    for (name, inputs, wanted) in [
        ("wants", "inputs.self.submodules = true;", true),
        ("plain", "inputs = { };", false),
    ] {
        let up = base.join(name);
        fs::create_dir_all(&up).unwrap();
        git(&up, &["init", "-q", "-b", "main"]);
        git(&up, &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "-q",
            "add",
            sub.to_str().unwrap(),
            "sub",
        ]);
        fs::write(
            up.join("flake.nix"),
            format!("{{\n  {inputs}\n  outputs = _: {{ }};\n}}\n"),
        )
        .unwrap();
        git(&up, &["add", "-A"]);
        git(&up, &["commit", "-qm", "init"]);

        let url = format!("git+file://{}", up.display());
        add(&project, &add_args(name, &url)).unwrap();
        let lock = project.load_lock().unwrap();
        let node = lock.get(name);
        assert!(
            matches!(node, Some(&LockedNode::Git { submodules, .. }) if submodules == wanted),
            "{name}: {node:?}"
        );
    }
    let inputs = project.load_pins().unwrap().inputs().unwrap();
    assert!(inputs.iter().all(|input| !input.submodules));
}

/// whether git runs here, for a test that makes its fixtures with it
fn git_or_skip() -> bool {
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
fn git(dir: &Path, args: &[&str]) {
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
