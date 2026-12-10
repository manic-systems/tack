// SPDX-License-Identifier: EUPL-1.2

//! a private repo over smart http, read with what a git credential helper
//! gives, as git reads it: `git http-backend` behind basic auth on
//! loopback, and a helper of the test's own, never the user's

use std::{
    env,
    fs,
    io::{
        BufRead as _,
        BufReader,
        Read as _,
        Write as _,
    },
    net::{
        TcpListener,
        TcpStream,
    },
    os::unix::fs::PermissionsExt as _,
    path::{
        Path,
        PathBuf,
    },
    process::{
        Command,
        Stdio,
    },
    thread,
};

use data_encoding::BASE64;

use super::{
    auth::TEST_GIT_CONFIG,
    git,
    locked_file,
    report_line,
};
use crate::{
    commands::{
        self,
        Selection,
    },
    lock::LockedNode,
    project::Project,
    report::TreeTarget,
};

const USER: &str = "boss@atagen.co";
const SECRET: &str = "s3cr3t";

/// whether git is there to serve and fill credentials with; when it isn't,
/// as in the nix build sandbox, the test skips
fn git_or_skip() -> bool {
    let found = Command::new("git")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !found {
        eprintln!("skipping: git isn't on PATH, as in the nix build sandbox");
    }
    found
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .stdout(Stdio::null())
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?}");
}

/// a bare repo `repo.git` under `root` with one commit; its head
fn bare_repo(root: &Path) -> String {
    bare_repo_with(root, &[("flake.nix", "{ outputs = _: { }; }\n")])
}

/// [`bare_repo`], its commit holding `files`, each a path and its text
fn bare_repo_with(root: &Path, files: &[(&str, &str)]) -> String {
    let work = root.join("work");
    fs::create_dir_all(&work).expect("work tree");
    git(&work, &["init", "-q", "-b", "main"]);
    for &(path, text) in files {
        fs::write(work.join(path), text).expect("a file");
    }
    git(&work, &["add", "."]);
    git(&work, &["commit", "-q", "-m", "init"]);
    git(root, &["clone", "-q", "--bare", "work", "repo.git"]);
    let head = Command::new("git")
        .args(["rev-parse", "HEAD"])
        .current_dir(&work)
        .output()
        .expect("rev-parse");
    String::from_utf8_lossy(&head.stdout).trim().to_owned()
}

/// one request, its head lines and its body
fn read_request(stream: &TcpStream) -> Option<(Vec<String>, Vec<u8>)> {
    let mut reader = BufReader::new(stream);
    let mut head = Vec::new();
    loop {
        let mut raw = String::new();
        if reader.read_line(&mut raw).ok()? == 0 {
            return None;
        }
        let line = raw.trim_end().to_owned();
        if line.is_empty() {
            break;
        }
        head.push(line);
    }
    let length = header(&head, "content-length").map_or(0, |value| value.parse().unwrap_or(0));
    let mut body = vec![0_u8; length];
    reader.read_exact(&mut body).ok()?;
    Some((head, body))
}

fn header<'a>(head: &'a [String], name: &str) -> Option<&'a str> {
    head.iter().find_map(|line| {
        let (key, value) = line.split_once(':')?;
        key.trim()
            .eq_ignore_ascii_case(name)
            .then_some(value.trim())
    })
}

/// `git http-backend` as CGI for one request, as an HTTP response
fn backend(root: &Path, head: &[String], body: &[u8]) -> Vec<u8> {
    let target = head
        .first()
        .and_then(|line| line.split_whitespace().nth(1))
        .unwrap_or("/");
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let method = head
        .first()
        .and_then(|line| line.split_whitespace().next())
        .unwrap_or("GET");
    let mut child = Command::new("git")
        .arg("http-backend")
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("CONTENT_TYPE", header(head, "content-type").unwrap_or(""))
        .env("CONTENT_LENGTH", body.len().to_string())
        .env("GIT_PROTOCOL", header(head, "git-protocol").unwrap_or(""))
        .env("REMOTE_USER", USER)
        .env("REMOTE_ADDR", "127.0.0.1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("git http-backend");
    child
        .stdin
        .take()
        .expect("its stdin")
        .write_all(body)
        .expect("the request body");
    let output = child.wait_with_output().expect("its response").stdout;
    let split = output
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|at| (at, 4))
        .or_else(|| {
            output
                .windows(2)
                .position(|window| window == b"\n\n")
                .map(|at| (at, 2))
        })
        .unwrap_or((output.len(), 0));
    let (cgi_head, rest) = output.split_at(split.0);
    let payload = rest.get(split.1..).unwrap_or_default();
    let cgi = String::from_utf8_lossy(cgi_head);
    let status = cgi
        .lines()
        .find_map(|line| line.strip_prefix("Status: "))
        .unwrap_or("200 OK")
        .to_owned();
    let headers = cgi
        .lines()
        .filter(|line| !line.starts_with("Status: ") && !line.is_empty())
        .flat_map(|line| [line, "\r\n"])
        .collect::<String>();
    let mut response = format!(
        "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    )
    .into_bytes();
    response.extend_from_slice(payload);
    response
}

/// `root`'s repos over smart http on loopback, for requests with the basic
/// auth of [`USER`] and [`SECRET`]; anything else gets a 401. The base url
fn serve(repos: &Path) -> String {
    serve_as(repos, true)
}

/// [`serve`], with a `login` or without one
fn serve_as(repos: &Path, login: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
    let base = format!("http://{}", listener.local_addr().expect("its address"));
    let root = repos.to_path_buf();
    let wanted = format!(
        "Basic {}",
        BASE64.encode(format!("{USER}:{SECRET}").as_bytes())
    );
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut conn) = stream else {
                continue;
            };
            let Some((head, body)) = read_request(&conn) else {
                continue;
            };
            let response = if !login || header(&head, "authorization") == Some(wanted.as_str()) {
                backend(&root, &head, &body)
            } else {
                b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"git\"\r\nContent-Length: \
                  0\r\nConnection: close\r\n\r\n"
                    .to_vec()
            };
            drop(conn.write_all(&response));
        }
    });
    base
}

/// a helper that answers as a password manager may: with a `host` of its
/// own, a login page's url, and an email for a username; asked with the
/// repo's path, as `credential.useHttpPath` has git ask, it gives the
/// credential the server takes, and asked without one, the web login's,
/// which it doesn't. What it was asked is left in `asked`
fn helper_config(dir: &Path) -> PathBuf {
    let helper = dir.join("helper");
    let asked = dir.join("asked");
    fs::write(
        &helper,
        format!(
            "#!/bin/sh\ntest \"$1\" = get || exit 0\ninput=$(cat)\nprintf '%s\\n' \"$input\" > \
             '{}'\ncase \"$input\" in *path=repo.git*) secret={SECRET} ;; *) secret=web-login ;; \
             esac\nprintf 'protocol=https\\nhost=https://forge.example/user/login?redirect_to=%%2Fexplore\\nusername={USER}\\npassword=%s\\n' \"$secret\"\n",
            asked.display()
        ),
    )
    .expect("the helper");
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o755)).expect("make it runnable");
    let config = dir.join("gitconfig");
    fs::write(
        &config,
        format!(
            "[credential]\n\thelper = {}\n\tuseHttpPath = true\n",
            helper.display()
        ),
    )
    .expect("the git config");
    config
}

/// the transport asks git's credential helpers with the repo's url, as git
/// does, so a helper keyed by repo path, or by host and port, answers; it takes
/// the username and password, whatever `host` the helper echoes back
#[test]
fn a_private_repo_reads_with_the_helpers_credential_for_it() {
    if !git_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().expect("scratch");
    let root = dir.path().canonicalize().expect("canonical scratch");
    let head = bare_repo(&root);
    let url = format!("{}/repo.git", serve(&root));
    let config = helper_config(&root);
    TEST_GIT_CONFIG.with_borrow_mut(|set| *set = Some(config));
    let tip = git::resolve_tip_ref(&url, None);
    TEST_GIT_CONFIG.with_borrow_mut(|set| *set = None);
    let asked = fs::read_to_string(root.join("asked")).unwrap_or_default();
    assert_eq!(
        tip.as_ref().map(|found| found.0.as_str()).ok(),
        Some(head.as_str()),
        "{tip:?}; the helper was asked: {asked}"
    );
    assert!(asked.contains("path=repo.git"), "{asked}");
    // the repo's scheme and port, as git asks, not https and the bare host
    let authority = url
        .trim_start_matches("http://")
        .trim_end_matches("/repo.git");
    assert!(asked.contains("protocol=http\n"), "{asked}");
    assert!(asked.contains(&format!("host={authority}\n")), "{asked}");
}

/// when git can't read a source's file and the download that follows fails
/// too, both say why, the sparse fetch's first, as it's often the one that
/// does
#[test]
fn a_failed_download_keeps_why_git_failed() {
    if !git_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().expect("scratch");
    let root = dir.path().canonicalize().expect("canonical scratch");
    bare_repo(&root);
    let url = format!("{}/repo.git", serve(&root));
    let node = LockedNode::from_value(serde_json::json!({
        "type": "git",
        "url": url,
        "rev": "1111111111111111111111111111111111111111",
        "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    }))
    .expect("a git node");
    TEST_GIT_CONFIG.with_borrow_mut(|set| *set = Some(helper_config(&root)));
    let found = locked_file(&node, "flake.lock");
    TEST_GIT_CONFIG.with_borrow_mut(|set| *set = None);
    let line = report_line(&found.expect_err("no such rev"));
    assert!(
        line.contains("; then downloading the tree failed too: "),
        "{line}"
    );
}

/// a flake on a forge whose raw files don't read, as a private repo's or a
/// plain git server's, is read through git, so tree shows its inputs rather
/// than none
#[test]
fn tree_shows_the_inputs_of_a_flake_only_git_reads() {
    if !git_or_skip() {
        return;
    }
    let dir = tempfile::tempdir().expect("scratch");
    let root = dir.path().canonicalize().expect("canonical scratch");
    let flake_lock = serde_json::json!({
        "nodes": {
            "root": {"inputs": {"u": "u"}},
            "u": {"locked": {"type": "github", "owner": "o", "repo": "u", "rev": "abc"}},
        },
        "root": "root",
        "version": 7_u8,
    });
    let head = bare_repo_with(&root, &[
        ("flake.nix", "{ outputs = _: { }; }\n"),
        ("flake.lock", &flake_lock.to_string()),
    ]);
    // as forges serve one file of a commit
    git(&root.join("repo.git"), &[
        "config",
        "uploadpack.allowFilter",
        "true",
    ]);
    let url = format!("{}/repo.git", serve_as(&root, false));
    let project = Project::at(root.join("project/.tack"));
    fs::create_dir_all(project.dir()).expect("the project");
    fs::write(
        project.pins_path(),
        format!("[inputs.p]\nurl = \"git+{url}\"\n"),
    )
    .expect("pins");
    let lock = serde_json::json!({"p": {
        "type": "git",
        "url": url,
        "rev": head,
        "narHash": "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    }});
    fs::write(project.lock_path(), lock.to_string()).expect("the lock");

    let report = commands::tree(&project, Selection::new(&[], &[])).expect("a tree");
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let shown = report.pins[0]
        .inputs
        .iter()
        .map(|input| {
            match input.target {
                TreeTarget::Locked { ref source, .. } => source.url.as_str(),
                TreeTarget::Repeated(_)
                | TreeTarget::Unknown(_)
                | TreeTarget::FollowsInput(_)
                | TreeTarget::FollowsPin(_)
                | TreeTarget::Omitted => "",
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(shown, ["github:o/u"]);
}
