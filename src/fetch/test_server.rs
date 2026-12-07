// SPDX-License-Identifier: EUPL-1.2

use std::{
    io::{
        Read as _,
        Write as _,
    },
    net::{
        TcpListener,
        TcpStream,
    },
    thread,
    time::Duration,
};

pub(super) fn read_request(stream: &mut TcpStream) -> Option<String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut request = Vec::new();
    let mut buf = [0_u8; 1024];
    loop {
        let read = stream.read(&mut buf).ok()?;
        if read == 0 {
            return (!request.is_empty()).then(|| String::from_utf8_lossy(&request).into_owned());
        }
        request.extend_from_slice(&buf[..read]);
        if request.windows(4).any(|window| window == b"\r\n\r\n") {
            return Some(String::from_utf8_lossy(&request).into_owned());
        }
    }
}

pub(super) fn write_response(stream: &mut TcpStream, head: &str, body: &str) {
    let response = format!(
        "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).unwrap();
}

/// the request's `Authorization` value, if it sent one
pub(super) fn authorization_of(request: &str) -> Option<&str> {
    request.lines().find_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("authorization")
            .then(|| value.trim())
    })
}

/// a server on loopback that answers every request with a 401; its base url,
/// `http://localhost:<port>`, a host no other test shares, as credentials
/// are kept per host
pub(super) fn login_wall() -> String {
    answering(|_| None)
}

/// a server on loopback that answers each request with the status line and
/// body `respond` gives for its head, or a 401 that asks for a login; its
/// base url, `http://localhost:<port>`
pub(super) fn answering(
    respond: impl Fn(&str) -> Option<(&'static str, String)> + Send + 'static,
) -> String {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let Some(request) = read_request(&mut stream) else {
                continue;
            };
            let (head, body) = respond(&request).unwrap_or((
                "401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"x\"",
                String::new(),
            ));
            let response = format!(
                "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            drop(stream.write_all(response.as_bytes()));
        }
    });
    format!("http://localhost:{port}")
}

/// one line with no `Debug` dump and no layers of gix's alternate form in it
pub(super) fn assert_one_line(line: &str) {
    for raw in ["\n", "Caused by", "Message {", "Io(", "Custom {", "\u{1b}"] {
        assert!(!line.contains(raw), "{raw:?} in {line}");
    }
}
