// SPDX-License-Identifier: EUPL-1.2

use std::{
    sync::OnceLock,
    time::Duration,
};

use rustls_native_certs::load_native_certs;
use serde::{
    Deserialize,
    Serialize,
    de::DeserializeOwned,
};
use ureq::{
    Agent,
    Body,
    RequestBuilder,
    config::RedirectAuthHeaders,
    http::{
        Method,
        Response,
        header::{
            ACCEPT,
            AUTHORIZATION,
            CONTENT_TYPE,
            COOKIE,
            LINK,
            LOCATION,
            USER_AGENT,
        },
    },
    tls::{
        Certificate,
        RootCerts,
        TlsConfig,
    },
    typestate::{
        WithBody,
        WithoutBody,
    },
};

use super::{
    auth::{
        Credential,
        netrc_credential_for_url,
        record_fetch_warning,
        with_credential_fallback,
        with_netrc_hint,
    },
    error::{
        FetchError,
        FetchResult,
    },
    extra_header::{
        self,
        Reach,
    },
    git_http::same_request_origin,
};

const TACK_USER_AGENT: &str = "tack";
const GITHUB_ACCEPT: &str = "application/vnd.github+json";
const GITHUB_DIFF_ACCEPT: &str = "application/vnd.github.diff";
const GITHUB_GRAPHQL_URL: &str = "https://api.github.com/graphql";
const GITHUB_GRAPHQL_TIMEOUT: Duration = Duration::from_secs(15);
const DIFF_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_BODY_BYTES: u64 = 10 * 1024 * 1024;
const APPLICATION_JSON: &str = "application/json";

pub(super) fn agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        let config = TlsConfig::builder()
            .root_certs(RootCerts::new_with_certs(&system_root_certs()))
            .build();
        Agent::config_builder()
            .tls_config(config)
            // error statuses come back as responses so their body and rate-limit
            // headers can explain the failure
            .http_status_as_error(false)
            .build()
            .into()
    })
}

fn system_root_certs() -> Vec<Certificate<'static>> {
    let loaded = load_native_certs();

    for err in &loaded.errors {
        record_fetch_warning(format!("loading CA certificates: {err}"));
    }

    if loaded.certs.is_empty() {
        record_fetch_warning(
            "no CA certificates found on the system, please set SSL_CERT_FILE to a PEM bundle"
                .to_owned(),
        );
    }

    loaded
        .certs
        .iter()
        .map(|der| Certificate::from_der(der).to_owned())
        .collect()
}

const MAX_REDIRECT_HOPS: u32 = 10;

fn read_ok_body(resp: &mut Response<Body>, what: &str) -> FetchResult<String> {
    if !resp.status().is_success() {
        return Err(FetchError::from_response(resp, what));
    }
    resp.body_mut()
        .with_config()
        .limit(MAX_BODY_BYTES)
        .read_to_string()
        .map_err(|err| {
            if matches!(err, ureq::Error::BodyExceedsLimit(_)) {
                FetchError::Transport(format!(
                    "{what}: body exceeds {} MiB",
                    MAX_BODY_BYTES / (1024 * 1024)
                ))
            } else {
                FetchError::Transport(format!("read {what}: {err}"))
            }
        })
}

#[derive(Clone, Copy)]
pub(super) struct HttpClient {
    agent: &'static Agent,
}

impl HttpClient {
    pub(super) fn global() -> Self {
        Self { agent: agent() }
    }

    pub(super) fn get(self, url: &str) -> RequestBuilder<WithoutBody> {
        Self::with_tack_headers(self.agent.get(url))
    }

    pub(super) fn call_ok(
        self,
        request: RequestBuilder<WithoutBody>,
        what: &str,
    ) -> FetchResult<Response<Body>> {
        let mut resp = self
            .call(request)
            .map_err(|err| FetchError::from_ureq(err, what))?;
        if !resp.status().is_success() {
            return Err(FetchError::from_response(&mut resp, what));
        }
        Ok(resp)
    }

    pub(super) fn call(
        self,
        request: RequestBuilder<WithoutBody>,
    ) -> Result<Response<Body>, ureq::Error> {
        self.call_reaching(request, Reach::Scoped)
    }

    /// ureq forwards custom headers across redirects, so follow them by hand
    pub(super) fn call_reaching(
        self,
        request: RequestBuilder<WithoutBody>,
        reach: Reach,
    ) -> Result<Response<Body>, ureq::Error> {
        let Some(start) = request.uri_ref().map(ToString::to_string) else {
            return request.call();
        };
        let extra = extra_header::for_url(&start, reach);
        if extra.is_empty() {
            return request.call();
        }
        let head = request.method_ref() == Some(&Method::HEAD);
        let headers = request.headers_ref().cloned().unwrap_or_default();
        let extensions = request.extensions_ref().cloned().unwrap_or_default();
        let mut hop = extra_header::apply(request, &extra);
        let mut current = start.clone();
        for _ in 0..MAX_REDIRECT_HOPS {
            let resp = hop.config().max_redirects(0).build().call()?;
            let Some(next) = matches!(resp.status().as_u16(), 301 | 302 | 303 | 307 | 308)
                .then(|| redirect_location(&resp))
                .flatten()
                .and_then(|location| resolve_location(&current, &location))
            else {
                return Ok(resp);
            };
            let same_origin = same_request_origin(&start, &next);
            let mut next_request = if head {
                self.agent.head(&next)
            } else {
                self.agent.get(&next)
            };
            if let Some(next_headers) = next_request.headers_mut() {
                next_headers.clone_from(&headers);
                if !same_origin {
                    next_headers.remove(AUTHORIZATION);
                    next_headers.remove(COOKIE);
                }
            }
            if let Some(next_extensions) = next_request.extensions_mut() {
                next_extensions.extend(extensions.clone());
            }
            let hop_reach = if same_origin { reach } else { Reach::Scoped };
            hop = extra_header::apply(next_request, &extra_header::for_url(&next, hop_reach));
            current = next;
        }
        Err(ureq::Error::TooManyRedirects)
    }

    /// the final response plus the first immutable `Link` from any hop, because
    /// nixos channels send it on the redirect, which ureq's own following hides
    pub(super) fn through_redirects(
        self,
        url: &str,
        head: bool,
    ) -> FetchResult<(Response<Body>, Option<String>)> {
        let mut current = url.to_owned();
        let mut immutable = None;
        for _ in 0..MAX_REDIRECT_HOPS {
            let request = if head {
                self.agent.head(&current)
            } else {
                self.agent.get(&current)
            };
            let mut resp = extra_header::apply(
                Self::with_netrc(Self::with_tack_headers(request), &current),
                &extra_header::for_url(&current, Reach::Scoped),
            )
            .config()
            .max_redirects(0)
            .build()
            .call()
            .map_err(|err| FetchError::from_ureq(err, &current))?;
            immutable = immutable.or_else(|| link_immutable_of(&resp));
            let Some(next) =
                redirect_location(&resp).and_then(|location| resolve_location(&current, &location))
            else {
                if !resp.status().is_success() {
                    return Err(with_netrc_hint(FetchError::from_response(
                        &mut resp, &current,
                    )));
                }
                return Ok((resp, immutable));
            };
            current = next;
        }
        Err(FetchError::Transport(format!(
            "too many redirects probing {url}"
        )))
    }

    /// git only follows redirects on its first request
    fn post(self, url: &str) -> RequestBuilder<WithBody> {
        let extra = extra_header::for_url(url, Reach::Scoped);
        let request = extra_header::apply(Self::with_tack_headers(self.agent.post(url)), &extra);
        if extra.is_empty() {
            request
        } else {
            request.config().max_redirects(0).build()
        }
    }

    /// a plain url fetch authenticated from netrc, as nix's own fetchers do
    pub(super) fn get_netrc(self, url: &str) -> RequestBuilder<WithoutBody> {
        Self::with_netrc(self.get(url), url)
            .config()
            .redirect_auth_headers(RedirectAuthHeaders::SameHost)
            .build()
    }

    pub(super) fn call_netrc(self, url: &str) -> FetchResult<Response<Body>> {
        self.call_ok(self.get_netrc(url), url)
            .map_err(with_netrc_hint)
    }

    fn with_netrc<B>(request: RequestBuilder<B>, url: &str) -> RequestBuilder<B> {
        match netrc_credential_for_url(url) {
            Some(credential) => request.header(AUTHORIZATION, credential.authorization()),
            None => request,
        }
    }

    fn with_tack_headers<B>(request: RequestBuilder<B>) -> RequestBuilder<B> {
        request.header(USER_AGENT, TACK_USER_AGENT)
    }

    fn with_github_headers<B>(request: RequestBuilder<B>) -> RequestBuilder<B> {
        request.header(ACCEPT, GITHUB_ACCEPT)
    }

    fn with_json_body<B>(request: RequestBuilder<B>) -> RequestBuilder<B> {
        request.header(CONTENT_TYPE, APPLICATION_JSON)
    }

    /// `Authorization` because ureq drops it on redirect, a custom header like
    /// gitlab's `PRIVATE-TOKEN` would follow the redirect to any host
    pub(super) fn with_credential<B>(
        request: RequestBuilder<B>,
        credential: Credential,
    ) -> RequestBuilder<B> {
        match credential {
            Credential::Token(token) => request.header(AUTHORIZATION, format!("Bearer {token}")),
            Credential::Anonymous => request,
        }
    }

    pub(super) fn github_json<T>(self, url: &str, timeout_limit: Option<Duration>) -> FetchResult<T>
    where
        T: DeserializeOwned,
    {
        self.github_json_page(url, timeout_limit)
            .map(|(parsed, _)| parsed)
    }

    /// the parsed body with the `rel="next"` URL of a paginated listing
    pub(super) fn github_json_page<T>(
        self,
        url: &str,
        timeout_limit: Option<Duration>,
    ) -> FetchResult<(T, Option<String>)>
    where
        T: DeserializeOwned,
    {
        with_credential_fallback("github.com", true, |credential| {
            let mut req =
                Self::with_credential(Self::with_github_headers(self.get(url)), credential);
            if let Some(timeout) = timeout_limit {
                req = req.config().timeout_global(Some(timeout)).build();
            }
            let mut resp = self.call_ok(req, url)?;
            let next = resp
                .headers()
                .get(LINK)
                .and_then(|header| header.to_str().ok())
                .and_then(|header| link_with_rel(header, &["next"]));
            let body = read_ok_body(&mut resp, url)?;
            serde_json::from_str::<T>(&body)
                .map(|parsed| (parsed, next))
                .map_err(|err| FetchError::Github(format!("api {url}: invalid json: {err}")))
        })
    }

    pub(super) fn github_diff(self, url: &str) -> FetchResult<String> {
        with_credential_fallback("github.com", true, |credential| {
            let request =
                Self::with_credential(self.get(url).header(ACCEPT, GITHUB_DIFF_ACCEPT), credential)
                    .config()
                    .timeout_global(Some(DIFF_TIMEOUT))
                    .build();
            let mut resp = self.call_ok(request, url)?;
            read_ok_body(&mut resp, url)
        })
    }

    pub(super) fn gitlab_json<T>(
        self,
        url: &str,
        host: &str,
        timeout_limit: Option<Duration>,
    ) -> FetchResult<T>
    where
        T: DeserializeOwned,
    {
        with_credential_fallback(host, true, |credential| {
            let mut req =
                Self::with_credential(self.get(url).header(ACCEPT, APPLICATION_JSON), credential);
            if let Some(timeout) = timeout_limit {
                req = req.config().timeout_global(Some(timeout)).build();
            }
            let mut resp = self.call_ok(req, url)?;
            let body = read_ok_body(&mut resp, url)?;
            serde_json::from_str::<T>(&body)
                .map_err(|err| FetchError::Gitlab(format!("api {url}: invalid json: {err}")))
        })
    }

    pub(super) fn github_graphql<V, T>(self, query: &str, variables: &V) -> FetchResult<T>
    where
        V: Serialize,
        T: DeserializeOwned,
    {
        let payload = serde_json::to_string(&GraphqlRequest { query, variables })
            .map_err(|err| FetchError::Github(format!("serialize graphql request: {err}")))?;

        with_credential_fallback("github.com", false, |credential| {
            let mut resp = Self::with_credential(
                Self::with_json_body(Self::with_github_headers(self.post(GITHUB_GRAPHQL_URL))),
                credential,
            )
            .config()
            .timeout_global(Some(GITHUB_GRAPHQL_TIMEOUT))
            .build()
            .send(payload.as_str())
            .map_err(|err| FetchError::from_ureq(err, "github graphql"))?;

            let body = read_ok_body(&mut resp, "github graphql")?;

            let parsed = serde_json::from_str::<GraphqlResponse<T>>(&body)
                .map_err(|err| FetchError::Github(format!("graphql invalid json: {err}")))?;

            if let Some(error) = parsed.errors.first() {
                let message = error.message();
                if error.is_auth() {
                    return Err(FetchError::Auth {
                        what:   message.to_owned(),
                        reason: Some(message.to_owned()),
                    });
                }
                return Err(FetchError::Github(format!("graphql: {message}")));
            }

            parsed
                .data
                .ok_or_else(|| FetchError::Github("graphql response missing data".to_owned()))
        })
    }

    pub(super) fn raw_text(self, url: &str, credential_host: Option<&str>) -> FetchResult<String> {
        credential_host.map_or_else(
            || {
                self.read_text(self.get_netrc(url), url)
                    .map_err(with_netrc_hint)
            },
            |host| {
                with_credential_fallback(host, true, |credential| {
                    self.read_text(Self::with_credential(self.get(url), credential), url)
                })
            },
        )
    }

    fn read_text(self, request: RequestBuilder<WithoutBody>, url: &str) -> FetchResult<String> {
        let timed = request.config().timeout_global(Some(DIFF_TIMEOUT)).build();
        let mut resp = self.call_ok(timed, url)?;
        read_ok_body(&mut resp, url)
    }
}

#[derive(Serialize)]
struct GraphqlRequest<'a, V> {
    query:     &'a str,
    variables: &'a V,
}

#[derive(Deserialize)]
struct GraphqlResponse<T> {
    data:   Option<T>,
    #[serde(default)]
    errors: Vec<GraphqlError>,
}

#[derive(Deserialize)]
struct GraphqlError {
    #[serde(default)]
    message: String,
    #[serde(rename = "type")]
    kind:    Option<String>,
}

impl GraphqlError {
    fn message(&self) -> &str {
        if self.message.is_empty() {
            "github graphql error"
        } else {
            &self.message
        }
    }

    fn is_auth(&self) -> bool {
        self.kind
            .as_deref()
            .is_some_and(|kind| matches!(kind, "FORBIDDEN" | "UNAUTHORIZED"))
            || {
                let lower = self.message.to_ascii_lowercase();
                lower.contains("bad credentials")
                    || lower.contains("forbidden")
                    || lower.contains("unauthorized")
            }
    }
}

/// the target of the first `Link` header entry carrying one of `rels`
pub(super) fn link_with_rel(header: &str, rels: &[&str]) -> Option<String> {
    for raw_part in header.split(',') {
        let part = raw_part.trim();
        let Some((url_part, params)) = part.split_once(';') else {
            continue;
        };
        let Some(url) = url_part
            .trim()
            .strip_prefix('<')
            .and_then(|inner| inner.strip_suffix('>'))
        else {
            continue;
        };
        for param in params.split(';') {
            let Some((key, raw_value)) = param.trim().split_once('=') else {
                continue;
            };
            if key.trim().eq_ignore_ascii_case("rel")
                && rels.contains(&raw_value.trim().trim_matches('"'))
            {
                return Some(url.to_owned());
            }
        }
    }
    None
}

fn link_immutable_of(resp: &Response<Body>) -> Option<String> {
    resp.headers()
        .get(LINK)
        .and_then(|header| header.to_str().ok())
        .and_then(|header| link_with_rel(header, &["immutable", "immutable_link"]))
}

/// [`None`] when the response isn't a redirect or names nowhere to go
fn redirect_location(resp: &Response<Body>) -> Option<String> {
    resp.status().is_redirection().then(|| {
        resp.headers()
            .get(LOCATION)
            .and_then(|header| header.to_str().ok())
            .map(str::to_owned)
    })?
}

/// `http::Uri` carries no reference resolution of its own
fn resolve_location(base: &str, location: &str) -> Option<String> {
    if location.starts_with("https://") || location.starts_with("http://") {
        return Some(location.to_owned());
    }
    let (scheme, rest) = base.split_once("://")?;
    if location.starts_with("//") {
        return Some(format!("{scheme}:{location}"));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    if location.starts_with('/') {
        return Some(format!("{scheme}://{authority}{location}"));
    }
    let stem = base.split(['?', '#']).next().unwrap_or(base);
    if location.starts_with('?') {
        return Some(format!("{stem}{location}"));
    }
    let dir = stem.rsplit_once('/').map_or(stem, |(dir, _)| dir);
    Some(format!("{dir}/{location}"))
}
