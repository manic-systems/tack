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
use crate::render::without_userinfo;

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

    /// a 401 from the host a request was redirected to, which tack sends no
    /// credential: one for the host asked would be stripped on the way, and
    /// one for the host that answers was never asked for
    fn redirected_login(asked: &str, landed: &str) -> Self {
        Self {
            kind:    io::ErrorKind::Other,
            message: format!(
                "authentication required for {}, which {} redirected to; tack sends no credential \
                 across a redirect to another host, so use that host's url",
                host_label(landed),
                host_label(asked)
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
    /// a 401, and where it came from when a redirect took the request to
    /// another host
    Unauthorized(Option<String>),
    Failed(HttpFailure),
}

fn send_once(
    agent: &'static Agent,
    attempt: Attempt<'_>,
    header_lines: &[String],
) -> Result<SendOutcome, HttpError> {
    let Attempt {
        method,
        url,
        body,
        reach,
    } = attempt;
    // a failed status is a response, so a 401 says where it landed
    let sent = match method {
        Method::Get => {
            let request = apply_headers(agent.get(url), header_lines)
                .config()
                .http_status_as_error(false)
                .build();
            HttpClient::global().call_reaching(request, reach)
        },
        Method::Post => {
            let extra = extra_header::for_url(url, reach);
            let request = extra_header::apply(apply_headers(agent.post(url), header_lines), &extra)
                .config()
                .http_status_as_error(false);
            if extra.is_empty() {
                request.build().send(body)
            } else {
                request.max_redirects(0).build().send(body)
            }
        },
    };
    let response = match sent {
        Ok(response) => response,
        Err(UreqError::StatusCode(401)) => return Ok(SendOutcome::Unauthorized(None)),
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
        let landed = response.get_uri().to_string();
        return Ok(SendOutcome::Unauthorized(
            (!same_request_origin(url, &landed)).then_some(landed),
        ));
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
    let attempt = Attempt {
        method,
        url,
        body,
        reach,
    };

    if let Some(known_host) = host.as_deref() {
        // the one the repo took before goes in place of any gix carries,
        // from the url's userinfo, which the repo may have refused
        let taken = auth::cached_http_credential(&repo_url(url));
        let own = if has_authorization(&header_lines) {
            taken
        } else {
            // auth failure gets 404 instead of 401
            // our own credential has to come before the configured one
            taken.or_else(|| {
                extra_header::for_url(url, reach)
                    .iter()
                    .any(ExtraHeader::is_authorization)
                    .then(|| auth::token_or_netrc_credential(known_host))?
            })
        };
        if let Some(cred) = own.as_ref() {
            header_lines.retain(|header| !is_authorization_header(header));
            header_lines.push(format!("Authorization: {}", cred.authorization()));
        }
    }

    match send_once(agent, attempt, &header_lines)? {
        SendOutcome::Response(response) => Ok(ok_response(response)),
        SendOutcome::Failed(failure) => Ok(failed_response(failure)),
        SendOutcome::Unauthorized(Some(landed)) => {
            Ok(failed_response(HttpFailure::redirected_login(url, &landed)))
        },
        SendOutcome::Unauthorized(None) => {
            retry_with_auth(agent, attempt, header_lines, host.as_deref())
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

/// a request that got a 401, sent again with each credential the ladder
/// finds for its repo in turn, in place of any it carried, until one is
/// taken: what it carried, the url's own or one an earlier request took,
/// may not be the one this repo takes. None is sent twice, so it ends; and
/// none crosses hosts, as a 401 a redirect landed at names that host
/// instead. tack never calls `git credential reject`, so a helper's store
/// is left as it is, and only this run stops offering what was refused
fn retry_with_auth(
    agent: &'static Agent,
    attempt: Attempt<'_>,
    mut header_lines: Vec<String>,
    host: Option<&str>,
) -> Result<UreqResponse, HttpError> {
    // the host and port asked, as a host may serve each port its own way
    let label = host_label(attempt.url);
    let mut refused = header_lines
        .iter()
        .filter(|header| is_authorization_header(header))
        .filter_map(|header| header.split_once(':'))
        .map(|(_, value)| value.trim().to_owned())
        .collect::<Vec<_>>();
    header_lines.retain(|header| !is_authorization_header(header));
    let named = repo_url(attempt.url);
    let repo = named.as_str();
    let Some(known_host) = host else {
        return Ok(failed_response(HttpFailure::no_usable_credential(&label)));
    };
    for cred in auth::retry_credentials(known_host, repo) {
        if refused.iter().any(|sent| sent == cred.authorization()) {
            continue;
        }
        let mut lines = header_lines.clone();
        lines.push(format!("Authorization: {}", cred.authorization()));
        match send_once(agent, attempt, &lines)? {
            SendOutcome::Response(response) => {
                auth::settle_http_credential(repo, Some(cred));
                return Ok(ok_response(response));
            },
            // taken, though the request failed otherwise
            SendOutcome::Failed(failure) => {
                auth::settle_http_credential(repo, Some(cred));
                return Ok(failed_response(failure));
            },
            SendOutcome::Unauthorized(Some(landed)) => {
                return Ok(failed_response(HttpFailure::redirected_login(
                    attempt.url,
                    &landed,
                )));
            },
            SendOutcome::Unauthorized(None) => refused.push(cred.authorization().to_owned()),
        }
    }
    auth::settle_http_credential(repo, None);
    Ok(failed_response(HttpFailure::no_usable_credential(&label)))
}

/// a url's host and any port, as a message names the host that answered
fn host_label(url: &str) -> String {
    let parsed = url.parse::<Uri>().ok();
    let host = parsed.as_ref().and_then(Uri::host);
    match (host, parsed.as_ref().and_then(Uri::port_u16)) {
        (Some(name), Some(port)) => format!("{name}:{port}"),
        (Some(name), None) => name.to_owned(),
        (None, _) => without_userinfo(url),
    }
}

/// the repo a smart-http request is for, as git names it to its credential
/// helpers: its url without the service's own path and query, and without
/// a password of its own, which a helper would hand straight back, though
/// it's the one just refused; a username stays, as a helper may key by it
fn repo_url(url: &str) -> String {
    let path = url.split_once('?').map_or(url, |(path, _)| path);
    let repo = ["/info/refs", "/git-upload-pack", "/git-receive-pack"]
        .into_iter()
        .find_map(|service| path.strip_suffix(service))
        .unwrap_or(path);
    let Some((scheme, rest)) = repo.split_once("://") else {
        return repo.to_owned();
    };
    let (authority, tail) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    match authority.rsplit_once('@') {
        Some((userinfo, host)) => {
            let user = userinfo.split_once(':').map_or(userinfo, |(user, _)| user);
            format!("{scheme}://{user}@{host}{tail}")
        },
        None => repo.to_owned(),
    }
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
