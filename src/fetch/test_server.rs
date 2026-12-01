// SPDX-License-Identifier: EUPL-1.2

use std::{
    io::{
        Read as _,
        Write as _,
    },
    net::TcpStream,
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
