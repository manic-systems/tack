// SPDX-License-Identifier: EUPL-1.2

use std::{
    net::TcpListener,
    thread,
};

use super::HttpClient;
use crate::fetch::{
    auth::Credential,
    git_http::same_request_origin,
    test_server::{
        authorization_of,
        read_request,
        write_response,
    },
};

const TOKEN: &str = "s3cr3t";

fn get_with_token(url: &str) -> String {
    let http = HttpClient::global();
    let mut resp = http
        .call(HttpClient::with_credential(
            http.get(url),
            Credential::Token(TOKEN),
        ))
        .unwrap();
    assert_eq!(resp.status(), 200);
    resp.body_mut().read_to_string().unwrap()
}

#[test]
fn same_origin_redirect_keeps_the_credential() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!(
        "http://{}/repos/feel-co/ncro/commits/HEAD",
        listener.local_addr().unwrap()
    );
    let server = thread::spawn(move || {
        let mut requests = Vec::new();
        for _ in 0..2_u8 {
            let (mut stream, _) = listener.accept().unwrap();
            let request = read_request(&mut stream).unwrap();
            if request.starts_with("GET /repos/") {
                write_response(
                    &mut stream,
                    "301 Moved Permanently\r\nLocation: /repositories/1235500354/commits/HEAD",
                    "",
                );
            } else if authorization_of(&request) == Some("Bearer s3cr3t") {
                write_response(&mut stream, "200 OK", "moved");
            } else {
                write_response(&mut stream, "401 Unauthorized", "");
            }
            requests.push(request);
        }
        requests
    });

    assert_eq!(get_with_token(&url), "moved");
    let requests = server.join().unwrap();
    assert!(requests[1].starts_with("GET /repositories/1235500354/commits/HEAD "));
}

#[test]
fn cross_host_redirect_drops_the_credential() {
    let origin = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let elsewhere = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let url = format!(
        "http://{}/repos/owner/repo/tarball/HEAD",
        origin.local_addr().unwrap()
    );
    let location = format!(
        "http://localhost:{}/owner/repo/tar.gz/HEAD",
        elsewhere.local_addr().unwrap().port()
    );
    let origin_server = thread::spawn(move || {
        let (mut stream, _) = origin.accept().unwrap();
        let request = read_request(&mut stream).unwrap();
        write_response(
            &mut stream,
            &format!("302 Found\r\nLocation: {location}"),
            "",
        );
        request
    });
    let elsewhere_server = thread::spawn(move || {
        let (mut stream, _) = elsewhere.accept().unwrap();
        let request = read_request(&mut stream).unwrap();
        write_response(&mut stream, "200 OK", "tarball");
        request
    });

    assert_eq!(get_with_token(&url), "tarball");
    let first = origin_server.join().unwrap();
    let redirected = elsewhere_server.join().unwrap();
    assert_eq!(authorization_of(&first), Some("Bearer s3cr3t"));
    assert!(redirected.starts_with("GET /owner/repo/tar.gz/HEAD "));
    assert_eq!(authorization_of(&redirected), None);
}

#[test]
fn credential_origin_needs_the_same_scheme_host_and_port() {
    let api = "https://api.github.com/repos/feel-co/ncro/commits/HEAD";
    assert!(same_request_origin(
        api,
        "https://api.github.com/repositories/1235500354/commits/HEAD"
    ));
    assert!(same_request_origin(api, "https://API.github.com:443/x"));
    assert!(!same_request_origin(api, "http://api.github.com/x"));
    assert!(!same_request_origin(api, "https://codeload.github.com/x"));
    assert!(!same_request_origin(api, "https://api.github.com:8443/x"));
}
