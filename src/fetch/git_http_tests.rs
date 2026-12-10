// SPDX-License-Identifier: EUPL-1.2

use std::{
    net::TcpListener,
    sync::{
        Arc,
        Mutex,
    },
    thread,
};

use super::{
    Method,
    Reach,
    auth,
    http,
    repo_url,
    send_ureq,
};
use crate::fetch::test_server::{
    authorization_of,
    read_request,
    write_response,
};

#[test]
fn unauthorized_request_resolves_credential_and_retries_with_authorization() {
    let host = "127.0.0.1";
    auth::seed_resolvable_credential(host, "atagen", "s3cr3t");
    let listener = TcpListener::bind((host, 0)).unwrap();
    let url = format!(
        "http://{}/repo.git/info/refs?service=git-upload-pack",
        listener.local_addr().unwrap()
    );
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for _ in 0..2_u8 {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream).unwrap();
            let authorized = request
                .lines()
                .any(|line| line.to_ascii_lowercase().starts_with("authorization:"));
            if authorized {
                write_response(&mut stream, "200 OK", "refs");
                requests.push(request);
                break;
            }
            write_response(
                &mut stream,
                "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"git\"",
                "",
            );
            requests.push(request);
        }
        requests
    });

    let response = send_ureq(
        http::agent(),
        Method::Get,
        &url,
        Vec::<String>::new(),
        &[],
        Reach::GitTransport,
    )
    .unwrap();

    assert!(response.headers.is_ok());
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(
        !requests[0]
            .lines()
            .any(|line| line.to_ascii_lowercase().starts_with("authorization:"))
    );
    assert!(
        requests[1]
            .to_ascii_lowercase()
            .contains("authorization: basic yxrhz2vuonmzy3izda==")
    );
}

/// a server on `host` that answers each request with what `respond` gives
/// for it, a status line and its headers, and keeps the requests
fn recording(
    host: &str,
    respond: impl Fn(&str) -> String + Send + 'static,
) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((host, 0)).unwrap();
    let base = format!("http://{host}:{}", listener.local_addr().unwrap().port());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = Arc::clone(&seen);
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let Some(request) = read_request(&mut stream) else {
                continue;
            };
            let head = respond(&request);
            kept.lock().unwrap().push(request);
            write_response(&mut stream, &head, "refs");
        }
    });
    (base, seen)
}

const WANT_LOGIN: &str = "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"git\"";

/// a GET as the git transport sends it; why it failed, if it did
fn get(url: &str, headers: &[&str]) -> Option<String> {
    let response = send_ureq(
        http::agent(),
        Method::Get,
        url,
        headers,
        &[],
        Reach::GitTransport,
    )
    .unwrap();
    response.headers.err().map(|failure| failure.message)
}

fn basic(user: &str, secret: &str) -> String {
    format!(
        "Basic {}",
        data_encoding::BASE64.encode(format!("{user}:{secret}").as_bytes())
    )
}

/// a refused credential the request carried, a stale password in the pin's
/// url say, is retried once with the one the ladder finds for the repo,
/// which the repo's later requests carry instead
#[test]
fn a_refused_carried_credential_is_retried_with_the_repos_own() {
    let right = basic("atagen", "right");
    let wanted = right.clone();
    let (base, seen) = recording("127.0.0.1", move |request| {
        if authorization_of(request) == Some(wanted.as_str()) {
            "200 OK".to_owned()
        } else {
            WANT_LOGIN.to_owned()
        }
    });
    auth::seed_resolvable_credential("127.0.0.1", "atagen", "right");
    let carried = format!("Authorization: {}", basic("atagen", "stale"));
    let url = format!("{base}/stale.git/info/refs?service=git-upload-pack");
    assert_eq!(get(&url, &[carried.as_str()]), None);
    // the next request goes with the one the repo took, not the refused one
    let post = format!("{base}/stale.git/git-upload-pack");
    assert_eq!(get(&post, &[carried.as_str()]), None);
    let requests = seen.lock().unwrap().clone();
    let sent = requests
        .iter()
        .filter_map(|request| authorization_of(request))
        .collect::<Vec<_>>();
    assert_eq!(sent, [basic("atagen", "stale"), right.clone(), right]);
}

/// a credential that is refused isn't sent again: the retry ends once the
/// ladder has nothing new, and the repo's later requests don't offer it
#[test]
fn a_refused_credential_is_sent_once() {
    let (base, seen) = recording("127.0.0.1", |_| WANT_LOGIN.to_owned());
    auth::seed_resolvable_credential("127.0.0.1", "atagen", "wrong");
    let url = format!("{base}/refused.git/info/refs?service=git-upload-pack");
    let err = get(&url, &[]).unwrap();
    assert!(
        err.contains("authentication required for 127.0.0.1"),
        "{err}"
    );
    assert!(get(&url, &[]).is_some());
    let requests = seen.lock().unwrap().clone();
    let sent = requests
        .iter()
        .filter_map(|request| authorization_of(request))
        .collect::<Vec<_>>();
    assert_eq!(sent, [basic("atagen", "wrong")], "{requests:?}");
}

/// a 401 from the host a redirect landed at names that host, and the host
/// the pin names isn't asked for a credential it would only lose on the way
#[test]
fn a_login_a_redirect_landed_at_names_its_host() {
    let (wall, _) = recording("127.0.0.1", |_| WANT_LOGIN.to_owned());
    let target = wall.clone();
    let (base, seen) = recording("localhost", move |request| {
        let path = request.split_whitespace().nth(1).unwrap_or("/");
        format!("302 Found\r\nLocation: {target}{path}")
    });
    auth::seed_resolvable_credential("localhost", "atagen", "s3cr3t");
    let url = format!("{base}/moved.git/info/refs?service=git-upload-pack");
    let err = get(&url, &[]).unwrap();
    let landed = wall.trim_start_matches("http://");
    let asked = base.trim_start_matches("http://");
    assert!(
        err.contains(&format!(
            "authentication required for {landed}, which {asked} redirected to"
        )),
        "{err}"
    );
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// the repo a request is for, as its credential helpers are asked about it:
/// no service path or query, and no password of the url's own, which a
/// helper would only hand back
#[test]
fn a_repo_is_named_without_its_service_or_password() {
    assert_eq!(
        repo_url("https://u:stale@h.example:8443/o/r.git/info/refs?service=git-upload-pack"),
        "https://u@h.example:8443/o/r.git"
    );
    assert_eq!(
        repo_url("http://127.0.0.1:1/r.git/git-upload-pack"),
        "http://127.0.0.1:1/r.git"
    );
}
