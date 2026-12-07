// SPDX-License-Identifier: EUPL-1.2

use std::{
    fs,
    io,
};

use misstep::Report;

use super::report_line;
use crate::{
    fetch::{
        locked_file,
        test_server::{
            assert_one_line,
            login_wall,
        },
    },
    lock::LockedNode,
    project::Project,
    render::without_userinfo,
};

fn git_node(url: &str) -> LockedNode {
    LockedNode::from_value(serde_json::json!({
        "type": "git",
        "url": url,
        "rev": "1111111111111111111111111111111111111111",
        "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    }))
    .unwrap()
}

/// a git source behind a login fails in one line that says why, not in
/// gix's `Debug` tree of layers
#[test]
fn a_git_failure_reads_as_one_line_that_says_why() {
    let url = format!("{}/repo", login_wall());
    let err = locked_file(&git_node(&url), "flake.lock").unwrap_err();
    let line = report_line(&err);
    assert_one_line(&line);
    assert!(
        line.contains("authentication required for localhost"),
        "{line}"
    );
}

/// a password in a source's url never reaches what the user reads
#[test]
fn a_urls_password_stays_out_of_the_line() {
    let base = login_wall().replace("http://", "http://me:URLSECRET@");
    let err = locked_file(&git_node(&format!("{base}/repo")), "flake.lock").unwrap_err();
    let line = report_line(&err);
    assert_one_line(&line);
    assert!(
        !line.contains("URLSECRET") && !line.contains("me@"),
        "{line}"
    );
}

/// contexts say what was being done, newest first, and the cause says why
#[test]
fn a_reports_contexts_and_cause_are_kept() {
    let err = Report::new(io::Error::from(io::ErrorKind::PermissionDenied))
        .context("read path pin dir /big/deep")
        .context("lock big");
    assert_eq!(
        report_line(&err),
        "lock big: read path pin dir /big/deep: permission denied"
    );
}

/// text a remote controls carries no escape a terminal would act on
#[test]
fn a_remotes_escapes_never_reach_the_line() {
    let err = Report::new(io::Error::other(
        "remote said \u{1b}]0;PWNED\u{7}\u{1b}[31mno\nsecond line",
    ));
    let line = report_line(&err);
    assert_one_line(&line);
    assert_eq!(line, "remote said ]0;PWNED[31mno: second line");
}

/// a broken pins.toml names the line and column TOML stopped at, not only
/// the file
#[test]
fn a_broken_pins_toml_says_where() {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("pins.toml"), "[inputs]\nx = [\n").unwrap();
    let err = Report::new(
        Project::at(dir.path().to_path_buf())
            .load_pins()
            .unwrap_err(),
    );
    let line = report_line(&err);
    assert_one_line(&line);
    assert!(
        line.contains("pins.toml: TOML parse error at line 2, column 6"),
        "{line}"
    );
    assert!(!line.contains(" | "), "{line}");
}

/// a url shows without its userinfo wherever it sits in a text
#[test]
fn a_url_shows_without_its_userinfo() {
    assert_eq!(
        without_userinfo(
            "can't lock x: git HTTP GET https://me:s3cr3t@forge.example/o/r: denied, via \
             'git+ssh://git@host/o/r' and https://TOKEN@h?x=1"
        ),
        "can't lock x: git HTTP GET https://forge.example/o/r: denied, via \
         'git+ssh://host/o/r' and https://h?x=1"
    );
    assert_eq!(without_userinfo("me@host and a://"), "me@host and a://");
}
