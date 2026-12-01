// SPDX-License-Identifier: EUPL-1.2

use std::{
    net::TcpListener,
    thread,
};

use super::{
    Method,
    Reach,
    auth,
    http,
    send_ureq,
};
use crate::fetch::test_server::{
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
