// SPDX-License-Identifier: EUPL-1.2

use std::{
    error::Error,
    io::Read as _,
    time::{
        SystemTime,
        UNIX_EPOCH,
    },
};

use serde::Deserialize;
use ureq::{
    Body,
    http::{
        HeaderMap,
        Response,
    },
};

use crate::render::{
    printable,
    without_userinfo,
};

pub type FetchResult<T> = Result<T, FetchError>;

/// an error as one line: what its deepest source says, which the layers
/// above it, gix's among them, only restate, and never as `Debug`
pub fn root_cause(err: &(dyn Error + 'static)) -> String {
    let mut deepest = err;
    while let Some(source) = deepest.source() {
        deepest = source;
    }
    let said = one_line(&deepest.to_string());
    if said.is_empty() {
        one_line(&err.to_string())
    } else {
        said
    }
}

/// a report as a person reads it, in one line: its contexts, newest first,
/// then its error and the root cause the layers between only restate, each
/// as `Display` has it, never the alternate form, which gix makes its
/// `Debug` tree. Nothing in it a terminal would act on, and no url's
/// userinfo
pub fn report_line<E>(report: &misstep::Report<E>) -> String {
    let line = error_line(report.error());
    let mut parts = report
        .contexts()
        .iter()
        .rev()
        .map(|context| one_line(context.message()))
        .filter(|context| !context.is_empty() && !line.contains(context.as_str()))
        .collect::<Vec<_>>();
    parts.push(line);
    printable(&parts.join(": "))
}

/// an error as [`report_line`] has a report's
fn error_line(top: &(dyn Error + 'static)) -> String {
    let said = one_line(&top.to_string());
    if top.source().is_none() {
        return said;
    }
    let cause = root_cause(top);
    if said.contains(&cause) {
        said
    } else if cause.contains(&said) || said.is_empty() {
        cause
    } else {
        format!("{said}: {cause}")
    }
}

/// `text` on one line: its lines joined, blank ones and the source excerpts
/// of a parser's diagnostic (`1 | x = [`, `  |     ^`) left out, so a TOML
/// error keeps its line, column and reason
pub fn one_line(text: &str) -> String {
    let mut line = String::new();
    for part in text.lines().map(str::trim) {
        let excerpt = part
            .trim_start_matches(|ch: char| ch.is_ascii_digit())
            .trim_start()
            .starts_with('|');
        if part.is_empty() || excerpt {
            continue;
        }
        if !line.is_empty() {
            let joined = line.ends_with([':', ',', ';', '.', '(', '-']);
            line.push_str(if joined { " " } else { ": " });
        }
        line.push_str(part);
    }
    line
}

#[derive(thiserror::Error, Debug)]
pub enum FetchError {
    #[error("{} not found", without_userinfo(what))]
    NotFound { what: String },

    #[error("auth: {}", without_userinfo(what))]
    Auth { what: String },

    #[error("rate limited: {}", without_userinfo(what))]
    RateLimited { what: String },

    #[error("network: {}", without_userinfo(.0))]
    Transport(String),

    /// the remote's transport cannot fetch single trees and blobs
    #[error("sparse scan needs an http remote, not {}", without_userinfo(.0))]
    SparseUnsupported(String),

    #[error("decoding {}", without_userinfo(what))]
    Decode {
        what:   String,
        #[source]
        source: Box<dyn Error + Send + Sync>,
    },

    #[error("unexpected github response: {}", without_userinfo(.0))]
    Github(String),

    #[error("unexpected gitlab response: {}", without_userinfo(.0))]
    Gitlab(String),

    #[error("unexpected forge response: {}", without_userinfo(.0))]
    Forge(String),
}

impl FetchError {
    pub(super) fn from_status(status: u16, what: &str) -> Self {
        match status {
            401 | 403 => {
                Self::Auth {
                    what: what.to_owned(),
                }
            },
            404 => {
                Self::NotFound {
                    what: what.to_owned(),
                }
            },
            other => Self::Transport(format!("{what}: HTTP {other}")),
        }
    }

    #[expect(
        clippy::wildcard_enum_match_arm,
        reason = "ureq::Error is #[non_exhaustive]"
    )]
    pub(super) fn from_ureq(err: ureq::Error, what: &str) -> Self {
        match err {
            ureq::Error::StatusCode(code) => Self::from_status(code, what),
            other => Self::Transport(format!("{what}: {other}")),
        }
    }

    pub(super) fn from_response(resp: &mut Response<Body>, what: &str) -> Self {
        let status = resp.status().as_u16();
        if let Some(reason) = rate_limit_hint(resp.headers()) {
            return Self::RateLimited {
                what: format!("{what} ({reason})"),
            };
        }
        let labelled = read_api_error(resp)
            .map_or_else(|| what.to_owned(), |message| format!("{what}: {message}"));
        Self::from_status(status, &labelled)
    }

    pub(super) const fn is_credential_failure(&self) -> bool {
        matches!(*self, Self::Auth { .. } | Self::RateLimited { .. })
    }
}

#[derive(Deserialize)]
struct ApiErrorBody {
    message:           Option<String>,
    error:             Option<String>,
    error_description: Option<String>,
}

impl ApiErrorBody {
    fn detail(self) -> Option<String> {
        let raw = self.message.or(self.error_description).or(self.error)?;
        let clean = printable(raw.trim());
        if clean.is_empty() {
            return None;
        }
        Some(clean.chars().take(300).collect())
    }
}

fn read_api_error(resp: &mut Response<Body>) -> Option<String> {
    let mut body = String::new();
    resp.body_mut()
        .as_reader()
        .take(8 * 1024)
        .read_to_string(&mut body)
        .ok()?;
    serde_json::from_str::<ApiErrorBody>(&body)
        .ok()
        .and_then(ApiErrorBody::detail)
}

fn rate_limit_hint(headers: &HeaderMap) -> Option<String> {
    if let Some(secs) = header_value(headers, "retry-after") {
        return Some(format!("retry after {secs}s"));
    }
    if header_value(headers, "x-ratelimit-remaining").as_deref() == Some("0") {
        return Some(reset_hint(headers));
    }
    None
}

fn reset_hint(headers: &HeaderMap) -> String {
    let Some(reset) =
        header_value(headers, "x-ratelimit-reset").and_then(|raw| raw.parse::<u64>().ok())
    else {
        return "limit exhausted".to_owned();
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    if reset > now {
        format!("resets in ~{}m", (reset - now).div_ceil(60))
    } else {
        "limit exhausted".to_owned()
    }
}

fn header_value(headers: &HeaderMap, name: &str) -> Option<String> {
    headers.get(name)?.to_str().ok().map(str::to_owned)
}

#[cfg(test)]
#[path = "error_tests.rs"]
mod tests;
