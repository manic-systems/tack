// SPDX-License-Identifier: EUPL-1.2

use std::{
    any::Any,
    io::{
        self,
        BufRead,
        BufReader,
        Cursor,
        Read,
        Write,
    },
    sync::{
        Arc,
        Mutex,
    },
};

use gix::{
    Error as HttpError,
    error::ErrorExt as _,
};
use gix_transport::client::blocking_io::{
    Transport as BlockingTransport,
    http::{
        GetResponse,
        Http,
        PostBodyDataKind,
        PostResponse,
        connect_http,
    },
};
use misstep::OptionExt as _;
use ureq::{
    Agent,
    Body,
    Error as UreqError,
    RequestBuilder,
    ResponseExt as _,
    http::{
        HeaderMap,
        Response,
        Uri,
    },
};

use super::{
    auth,
    extra_header::{
        self,
        ExtraHeader,
        Reach,
    },
    http::{
        self,
        HttpClient,
    },
};

pub(super) fn boxed(parsed_url: gix::Url) -> Box<dyn BlockingTransport + Send> {
    Box::new(connect_http(
        UreqHttp::default(),
        parsed_url,
        gix_transport::Protocol::V2,
        false,
    ))
}

pub(super) struct UreqHttp {
    agent:               &'static Agent,
    redirected_base_url: Option<String>,
}

impl Default for UreqHttp {
    fn default() -> Self {
        Self {
            agent:               http::agent(),
            redirected_base_url: None,
        }
    }
}

impl UreqHttp {
    fn redirected_url(&self, url: &str, base_url: &str) -> String {
        self.redirected_base_url.as_deref().map_or_else(
            || url.to_owned(),
            |effective_base| replace_base_url(url, base_url, effective_base),
        )
    }

    fn remember_redirect(&mut self, url: &str, base_url: &str, effective_url: Option<&str>) {
        let Some(actual_url) = effective_url else {
            return;
        };
        if actual_url == url {
            return;
        }
        self.redirected_base_url = redirected_base_url(actual_url, base_url, url);
    }
}

impl Http for UreqHttp {
    type Headers = LazyHeaders;
    type PostBody = LazyPostBody;
    type ResponseBody = LazyResponseBody;

    fn get(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<GetResponse<Self::Headers, Self::ResponseBody>, HttpError> {
        let response = send_ureq(
            self.agent,
            Method::Get,
            url,
            headers,
            &[],
            Reach::GitTransport,
        )?;
        self.remember_redirect(url, base_url, response.effective_url.as_deref());
        Ok(GetResponse {
            headers: LazyHeaders::ready(response.headers),
            body:    LazyResponseBody::ready(response.body),
        })
    }

    fn post(
        &mut self,
        url: &str,
        base_url: &str,
        headers: impl IntoIterator<Item = impl AsRef<str>>,
        _body: PostBodyDataKind,
    ) -> Result<PostResponse<Self::Headers, Self::ResponseBody, Self::PostBody>, HttpError> {
        let effective_url = self.redirected_url(url, base_url);
        let mut header_lines = headers
            .into_iter()
            .map(|header| header.as_ref().to_owned())
            .collect::<Vec<_>>();
        let reach = if effective_url != url && !same_request_origin(url, &effective_url) {
            header_lines.retain(|header| !is_authorization_header(header));
            Reach::Scoped
        } else {
            Reach::GitTransport
        };
        let state = Arc::new(Mutex::new(PendingPost {
            agent: self.agent,
            url: effective_url,
            headers: header_lines,
            reach,
            request_body: Vec::new(),
            response: None,
        }));
        Ok(PostResponse {
            post_body: LazyPostBody {
                state: Arc::clone(&state),
            },
            headers:   LazyHeaders::pending(Arc::clone(&state)),
            body:      LazyResponseBody::pending(state),
        })
    }

    fn configure(&mut self, _config: &dyn Any) -> Result<(), HttpError> {
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Method {
    Get,
    Post,
}

impl Method {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
        }
    }
}

struct UreqResponse {
    headers:       Result<Vec<u8>, HttpFailure>,
    body:          LazyBody,
    effective_url: Option<String>,
}

#[derive(Clone)]
struct HttpFailure {
    kind:    io::ErrorKind,
    message: String,
}

impl HttpFailure {
    fn from_status(method: Method, url: &str, status: u16) -> Self {
        let kind = if status == 401 {
            io::ErrorKind::PermissionDenied
        } else if status >= 500 {
            io::ErrorKind::ConnectionAborted
        } else {
            io::ErrorKind::Other
        };
        let detail = match status {
            401 => "authentication required".to_owned(),
            403 => "permission denied".to_owned(),
            500.. => "remote server error".to_owned(),
            _ => format!("unexpected HTTP status {status}"),
        };
        Self {
            kind,
            message: format!(
                "git HTTP {} {url}: {detail} (HTTP {status})",
                method.as_str()
            ),
        }
    }

    /// avoid `PermissionDenied` gix may prompt
    fn no_usable_credential(host: &str) -> Self {
        Self {
            kind:    io::ErrorKind::Other,
            message: format!(
                "authentication required for {host}: no usable credential (tried nix.conf \
                 access-tokens, ~/.netrc, git credential helper)"
            ),
        }
    }

    fn from_http_error(url: &str, error: &HttpError) -> Self {
        let kind = if error.is_retryable() {
            io::ErrorKind::ConnectionAborted
        } else {
            io::ErrorKind::Other
        };
        Self {
            kind,
            message: format!("git HTTP POST {url}: {error}"),
        }
    }
}

impl From<HttpFailure> for io::Error {
    fn from(failure: HttpFailure) -> Self {
        Self::new(failure.kind, failure.message)
    }
}

enum LazyBody {
    Ready(Box<dyn Read + Send>),
    Error(Option<HttpFailure>),
}

impl Read for LazyBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match *self {
            Self::Ready(ref mut body) => body.read(buf),
            Self::Error(ref mut failure) => {
                Err(failure.take().map_or_else(
                    || io::Error::other("response body already failed"),
                    io::Error::from,
                ))
            },
        }
    }
}

struct PendingResponse {
    headers: Result<Vec<u8>, HttpFailure>,
    body:    Option<LazyBody>,
}

struct PendingPost {
    agent:        &'static Agent,
    url:          String,
    headers:      Vec<String>,
    reach:        Reach,
    request_body: Vec<u8>,
    response:     Option<Result<PendingResponse, HttpFailure>>,
}

pub(super) struct LazyPostBody {
    state: Arc<Mutex<PendingPost>>,
}

impl Write for LazyPostBody {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self
            .state
            .lock()
            .map_err(|_| io::Error::other("poisoned post body"))?;
        if guard.response.is_some() {
            return Err(io::Error::other(
                "git HTTP POST body written after the request was sent",
            ));
        }
        guard.request_body.extend_from_slice(buf);
        drop(guard);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(super) struct LazyResponseBody {
    pending: Option<Arc<Mutex<PendingPost>>>,
    reader:  Option<BufReader<LazyBody>>,
}

impl LazyResponseBody {
    fn ready(body: LazyBody) -> Self {
        Self {
            pending: None,
            reader:  Some(BufReader::new(body)),
        }
    }

    const fn pending(state: Arc<Mutex<PendingPost>>) -> Self {
        Self {
            pending: Some(state),
            reader:  None,
        }
    }

    fn reader(&mut self) -> io::Result<&mut BufReader<LazyBody>> {
        if self.reader.is_none() {
            let state = self
                .pending
                .take()
                .context("lazy response has no pending request")
                .map_err(io::Error::other)?;
            let body = take_pending_body(&state)?;
            self.reader = Some(BufReader::new(body));
        }
        self.reader
            .as_mut()
            .context("lazy response was not initialized")
            .map_err(io::Error::other)
    }
}

impl Read for LazyResponseBody {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.reader()?.read(buf)
    }
}

impl BufRead for LazyResponseBody {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.reader()?.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        if let Ok(reader) = self.reader() {
            reader.consume(amount);
        }
    }
}

pub(super) struct LazyHeaders {
    pending: Option<Arc<Mutex<PendingPost>>>,
    cursor:  Option<Cursor<Vec<u8>>>,
    failure: Option<HttpFailure>,
}

impl LazyHeaders {
    fn ready(headers: Result<Vec<u8>, HttpFailure>) -> Self {
        match headers {
            Ok(bytes) => {
                Self {
                    pending: None,
                    cursor:  Some(Cursor::new(bytes)),
                    failure: None,
                }
            },
            Err(failure) => {
                Self {
                    pending: None,
                    cursor:  None,
                    failure: Some(failure),
                }
            },
        }
    }

    const fn pending(state: Arc<Mutex<PendingPost>>) -> Self {
        Self {
            pending: Some(state),
            cursor:  None,
            failure: None,
        }
    }

    fn cursor(&mut self) -> io::Result<&mut Cursor<Vec<u8>>> {
        if let Some(failure) = self.failure.take() {
            return Err(io::Error::from(failure));
        }
        if self.cursor.is_none() {
            let state = self
                .pending
                .take()
                .context("lazy headers have no pending request")
                .map_err(io::Error::other)?;
            match pending_headers(&state)? {
                Ok(headers) => self.cursor = Some(Cursor::new(headers)),
                Err(failure) => return Err(io::Error::from(failure)),
            }
        }
        self.cursor
            .as_mut()
            .context("lazy headers were not initialized")
            .map_err(io::Error::other)
    }
}

impl Read for LazyHeaders {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.cursor()?.read(buf)
    }
}

impl BufRead for LazyHeaders {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.cursor()?.fill_buf()
    }

    fn consume(&mut self, amount: usize) {
        if let Ok(cursor) = self.cursor() {
            cursor.consume(amount);
        }
    }
}

fn ensure_pending_response(guard: &mut PendingPost) {
    if guard.response.is_none() {
        let response = send_ureq(
            guard.agent,
            Method::Post,
            &guard.url,
            guard.headers.iter(),
            &guard.request_body,
            guard.reach,
        )
        .map(|response| {
            PendingResponse {
                headers: response.headers,
                body:    Some(response.body),
            }
        })
        .map_err(|err| HttpFailure::from_http_error(&guard.url, &err));
        guard.response = Some(response);
    }
}

fn pending_headers(state: &Arc<Mutex<PendingPost>>) -> io::Result<Result<Vec<u8>, HttpFailure>> {
    let mut guard = state
        .lock()
        .map_err(|_| io::Error::other("poisoned post headers"))?;
    ensure_pending_response(&mut guard);
    guard
        .response
        .as_ref()
        .expect("response was just initialized")
        .as_ref()
        .map(|response| response.headers.clone())
        .map_err(|err| io::Error::from(err.clone()))
}

fn take_pending_body(state: &Arc<Mutex<PendingPost>>) -> io::Result<LazyBody> {
    let mut guard = state
        .lock()
        .map_err(|_| io::Error::other("poisoned post response"))?;
    ensure_pending_response(&mut guard);
    guard
        .response
        .as_mut()
        .expect("response was just initialized")
        .as_mut()
        .map_err(|err| io::Error::from(err.clone()))?
        .body
        .take()
        .context("post response body was already consumed")
        .map_err(io::Error::other)
}

enum SendOutcome {
    Response(Response<Body>),
    Unauthorized,
    Failed(HttpFailure),
}

fn send_once(
    agent: &'static Agent,
    method: Method,
    url: &str,
    header_lines: &[String],
    body: &[u8],
    reach: Reach,
) -> Result<SendOutcome, HttpError> {
    let sent = match method {
        Method::Get => {
            HttpClient::global().call_reaching(apply_headers(agent.get(url), header_lines), reach)
        },
        Method::Post => {
            let extra = extra_header::for_url(url, reach);
            let request = extra_header::apply(apply_headers(agent.post(url), header_lines), &extra);
            if extra.is_empty() {
                request.send(body)
            } else {
                request.config().max_redirects(0).build().send(body)
            }
        },
    };
    let response = match sent {
        Ok(response) => response,
        Err(UreqError::StatusCode(401)) => return Ok(SendOutcome::Unauthorized),
        Err(UreqError::StatusCode(status)) => {
            return Ok(SendOutcome::Failed(HttpFailure::from_status(
                method, url, status,
            )));
        },
        Err(err) => {
            return Err(err.raise());
        },
    };
    let status = response.status();
    if status == 401 {
        return Ok(SendOutcome::Unauthorized);
    }
    if !status.is_success() {
        return Ok(SendOutcome::Failed(HttpFailure::from_status(
            method,
            url,
            status.as_u16(),
        )));
    }
    Ok(SendOutcome::Response(response))
}

fn has_authorization(header_lines: &[String]) -> bool {
    header_lines
        .iter()
        .any(|header| is_authorization_header(header))
}

fn is_authorization_header(header: &str) -> bool {
    header
        .split_once(':')
        .is_some_and(|(name, _)| name.trim().eq_ignore_ascii_case("authorization"))
}

fn ok_response(response: Response<Body>) -> UreqResponse {
    let effective_url = response.get_uri().to_string();
    let formatted_headers = format_headers(response.headers());
    let (_parts, response_body) = response.into_parts();
    UreqResponse {
        headers:       Ok(formatted_headers),
        body:          LazyBody::Ready(Box::new(response_body.into_reader())),
        effective_url: Some(effective_url),
    }
}

fn failed_response(failure: HttpFailure) -> UreqResponse {
    UreqResponse {
        headers:       Err(failure.clone()),
        body:          LazyBody::Error(Some(failure)),
        effective_url: None,
    }
}

fn send_ureq(
    agent: &'static Agent,
    method: Method,
    url: &str,
    headers: impl IntoIterator<Item = impl AsRef<str>>,
    body: &[u8],
    reach: Reach,
) -> Result<UreqResponse, HttpError> {
    let mut header_lines = headers
        .into_iter()
        .map(|header| header.as_ref().to_owned())
        .collect::<Vec<_>>();
    let host = auth::credential_host(url);

    let mut sent_auth = has_authorization(&header_lines);
    if !sent_auth && let Some(known_host) = host.as_deref() {
        // auth failure gets 404 instead of 401
        // our own credential has to come before the configured one
        let own = auth::cached_http_credential(repo_url(url)).or_else(|| {
            extra_header::for_url(url, reach)
                .iter()
                .any(ExtraHeader::is_authorization)
                .then(|| auth::token_or_netrc_credential(known_host))?
        });
        if let Some(cred) = own.as_ref() {
            header_lines.push(format!("Authorization: {}", cred.authorization()));
        }
        sent_auth = own.is_some();
    }

    match send_once(agent, method, url, &header_lines, body, reach)? {
        SendOutcome::Response(response) => Ok(ok_response(response)),
        SendOutcome::Failed(failure) => Ok(failed_response(failure)),
        SendOutcome::Unauthorized => {
            retry_with_auth(
                agent,
                Attempt {
                    method,
                    url,
                    body,
                    reach,
                },
                header_lines,
                host.as_deref(),
                sent_auth,
            )
        },
    }
}

#[derive(Clone, Copy)]
struct Attempt<'a> {
    method: Method,
    url:    &'a str,
    body:   &'a [u8],
    reach:  Reach,
}

fn retry_with_auth(
    agent: &'static Agent,
    attempt: Attempt<'_>,
    mut header_lines: Vec<String>,
    host: Option<&str>,
    sent_auth: bool,
) -> Result<UreqResponse, HttpError> {
    let label = host.unwrap_or("the remote");
    let resolved = host
        .filter(|_| !sent_auth)
        .and_then(|known| auth::resolve_http_credential(known, repo_url(attempt.url)));
    let Some(cred) = resolved else {
        return Ok(failed_response(HttpFailure::no_usable_credential(label)));
    };
    header_lines.push(format!("Authorization: {}", cred.authorization()));
    match send_once(
        agent,
        attempt.method,
        attempt.url,
        &header_lines,
        attempt.body,
        attempt.reach,
    )? {
        SendOutcome::Response(response) => Ok(ok_response(response)),
        SendOutcome::Failed(failure) => Ok(failed_response(failure)),
        SendOutcome::Unauthorized => Ok(failed_response(HttpFailure::no_usable_credential(label))),
    }
}

/// the repo a smart-http request is for, as git names it to its credential
/// helpers: its url without the service's own path and query
fn repo_url(url: &str) -> &str {
    let path = url.split_once('?').map_or(url, |(path, _)| path);
    ["/info/refs", "/git-upload-pack", "/git-receive-pack"]
        .into_iter()
        .find_map(|service| path.strip_suffix(service))
        .unwrap_or(path)
}

fn apply_headers<B>(mut request: RequestBuilder<B>, headers: &[String]) -> RequestBuilder<B> {
    for header in headers {
        if let Some((name, value)) = header.split_once(':') {
            request = request.header(name.trim(), value.trim());
        }
    }
    request
}

fn redirected_base_url(actual_url: &str, base_url: &str, requested_url: &str) -> Option<String> {
    let tail = requested_url.strip_prefix(base_url)?;
    actual_url
        .strip_suffix(tail)
        .map(ToOwned::to_owned)
        .filter(|base| !base.is_empty())
}

fn replace_base_url(url: &str, base_url: &str, effective_base: &str) -> String {
    url.strip_prefix(base_url).map_or_else(
        || url.to_owned(),
        |tail| {
            let mut redirected = effective_base.to_owned();
            redirected.push_str(tail);
            redirected
        },
    )
}

pub(super) fn same_request_origin(left: &str, right: &str) -> bool {
    request_origin(left)
        .zip(request_origin(right))
        .is_some_and(|(left_origin, right_origin)| left_origin == right_origin)
}

fn request_origin(url: &str) -> Option<(String, Option<u16>, String)> {
    let uri = url.parse::<Uri>().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    let default_port = match scheme.as_str() {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    };
    Some((
        uri.host()?.to_ascii_lowercase(),
        uri.port_u16().filter(|port| Some(*port) != default_port),
        scheme,
    ))
}

fn format_headers(headers: &HeaderMap) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, value) in headers {
        out.extend_from_slice(name.as_str().as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.to_str().unwrap_or_default().as_bytes());
        out.push(b'\n');
    }
    out
}

#[cfg(test)]
#[path = "git_http_tests.rs"]
mod tests;
