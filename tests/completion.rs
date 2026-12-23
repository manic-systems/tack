// SPDX-License-Identifier: EUPL-1.2

use std::{
    fs,
    path::Path,
    process::{
        Command,
        Output,
    },
};

use tempfile::TempDir;

const PINS: &str = r#"
[inputs.nixpkgs]
url = "github:NixOS/nixpkgs/nixos-unstable"

[inputs.helix]
url = "github:helix-editor/helix"
patches = [
  "https://github.com/helix-editor/helix/pull/12345.diff",
  "patches/helix/local.patch",
]

[inputs.home-manager]
url   = "github:nix-community/home-manager"
group = "desktop"
"#;

fn tack(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tack"))
        .args(args)
        .env_remove("COMPLETE")
        .env_remove("COMPLETE_INDEX")
        .output()
        .expect("run tack")
}

fn protocol(shell: &str) -> Output {
    Command::new(env!("CARGO_BIN_EXE_tack"))
        .env("COMPLETE", shell)
        .output()
        .expect("run tack with COMPLETE")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("utf-8 stdout")
}

fn pins_project() -> TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(dir.path().join("pins.toml"), PINS).expect("write pins.toml");
    dir
}

fn complete(project: &Path, words: &[&str], typed: &str) -> Vec<String> {
    let mut line = vec!["--"];
    line.extend_from_slice(words);
    line.push(typed);
    let output = Command::new(env!("CARGO_BIN_EXE_tack"))
        .env("COMPLETE", "bash")
        .env("TACK_DIR", project)
        .args(&line)
        .output()
        .expect("run tack completion");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    stdout(&output).lines().skip(1).map(str::to_owned).collect()
}

#[test]
fn completion_prints_the_same_script_as_the_complete_protocol() {
    for shell in ["bash", "zsh", "fish", "nu", "elvish", "powershell"] {
        let from_subcommand = tack(&["completion", shell]);
        assert!(
            from_subcommand.status.success(),
            "{shell}: {}",
            String::from_utf8_lossy(&from_subcommand.stderr)
        );
        let from_protocol = protocol(shell);
        assert!(from_protocol.status.success());
        assert_eq!(
            stdout(&from_subcommand),
            stdout(&from_protocol),
            "{shell} script differs"
        );
        assert!(
            !stdout(&from_subcommand).is_empty(),
            "{shell} script is empty"
        );
    }
}

#[test]
fn completes_follow_targets_from_pins_toml() {
    let project = pins_project();
    let candidates = complete(
        project.path(),
        &["add", "newpin", "github:example/newpin", "--follows"],
        "",
    );
    assert!(candidates.iter().any(|candidate| candidate == "nixpkgs"));
    assert!(candidates.iter().any(|candidate| candidate == "helix"));
}

#[test]
fn completes_declared_patches_for_patch_rm() {
    let project = pins_project();
    let candidates = complete(project.path(), &["patch", "rm", "helix"], "");
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate == "https://github.com/helix-editor/helix/pull/12345.diff")
    );
    assert!(
        candidates
            .iter()
            .any(|candidate| candidate == "patches/helix/local.patch")
    );
}
