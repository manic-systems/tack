// SPDX-License-Identifier: EUPL-1.2

#[cfg(test)] use std::cell::RefCell;
use std::{
    collections::{
        BTreeSet,
        HashMap,
    },
    env,
    fmt,
    fs,
    iter,
    mem,
    net::IpAddr,
    path::{
        Path,
        PathBuf,
    },
    process::{
        Command,
        Stdio,
    },
    sync::{
        Mutex,
        OnceLock,
        PoisonError,
    },
};

use etcetera::BaseStrategy as _;
use ureq::http::Uri;

use super::error::{
    FetchError,
    FetchResult,
    one_line,
};
use crate::render::{
    printable,
    without_userinfo,
};

pub(super) fn token_for_host(host: &str) -> Option<&'static str> {
    let env_token = match host {
        "github.com" => github_env_token(),
        "gitlab.com" => gitlab_env_token(),
        _ => None,
    };
    env_token.or_else(|| nix_conf().tokens.get(host).map(String::as_str))
}

/// the env tokens tack fetches with, typed for nix's access-tokens, which
/// lose to nix.conf's for a host, as they would in the build
pub(super) fn nix_access_tokens() -> Vec<String> {
    let github = github_env_token().map(|token| format!("github.com={token}"));
    let gitlab = gitlab_env_token().map(|token| format!("gitlab.com=OAuth2:{token}"));
    github.into_iter().chain(gitlab).collect()
}

fn github_env_token() -> Option<&'static str> {
    static TOKEN: OnceLock<Option<String>> = OnceLock::new();
    TOKEN
        .get_or_init(|| non_empty_env("GITHUB_TOKEN").or_else(|| non_empty_env("GH_TOKEN")))
        .as_deref()
}

fn gitlab_env_token() -> Option<&'static str> {
    static TOKEN: OnceLock<Option<String>> = OnceLock::new();
    TOKEN
        .get_or_init(|| non_empty_env("GITLAB_TOKEN"))
        .as_deref()
}

/// a credential from the environment; tests never read the user's, as they
/// never run their credential helpers
fn non_empty_env(key: &str) -> Option<String> {
    if cfg!(test) {
        return None;
    }
    env::var(key).ok().filter(|value| !value.is_empty())
}

#[derive(Default)]
struct NixConf {
    tokens:     HashMap<String, String>,
    netrc_file: Option<PathBuf>,
}

fn nix_conf() -> &'static NixConf {
    static CONF: OnceLock<NixConf> = OnceLock::new();
    CONF.get_or_init(|| {
        let mut conf = NixConf::default();
        if nix_conf_scrape_enabled() {
            for file in nix_conf_files() {
                scrape_nix_conf(&file, &mut conf, 0);
            }
        }
        conf
    })
}

fn nix_conf_scrape_enabled() -> bool {
    !cfg!(test) && env_flag_enabled(env::var("TACK_NIX_CONF_TOKENS").ok().as_deref())
}

pub(super) fn env_flag_enabled(value: Option<&str>) -> bool {
    matches!(
        value.map(str::to_ascii_lowercase).as_deref(),
        Some(flag) if !matches!(flag, "" | "0" | "false" | "no" | "off")
    )
}

fn nix_conf_files() -> Vec<PathBuf> {
    let mut files = vec![PathBuf::from("/etc/nix/nix.conf")];
    if let Ok(strategy) = etcetera::choose_base_strategy() {
        files.push(strategy.config_dir().join("nix/nix.conf"));
    }
    if let Some(list) = env::var_os("NIX_USER_CONF_FILES") {
        files.extend(env::split_paths(&list));
    }
    files
}

fn scrape_nix_conf(path: &Path, conf: &mut NixConf, depth: u8) {
    const MAX_INCLUDE_DEPTH: u8 = 16;

    if depth > MAX_INCLUDE_DEPTH {
        return;
    }
    let Ok(contents) = fs::read_to_string(path) else {
        return;
    };
    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("!include") {
            let target = rest.trim_start_matches('?').trim();
            if !target.is_empty() {
                let included = path
                    .parent()
                    .filter(|_| !Path::new(target).is_absolute())
                    .map_or_else(|| PathBuf::from(target), |base| base.join(target));
                scrape_nix_conf(&included, conf, depth + 1);
            }
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let setting = key.trim();
        if setting == "netrc-file" {
            let target = value.trim();
            conf.netrc_file = (!target.is_empty()).then(|| PathBuf::from(target));
        }
        if matches!(setting, "access-tokens" | "extra-access-tokens") {
            for pair in value.split_whitespace() {
                // nix types gitlab tokens as `PAT:`/`OAuth2:`, bearer takes
                // both bare
                if let Some((host, typed_token)) = pair.split_once('=')
                    && let token = typed_token
                        .strip_prefix("PAT:")
                        .or_else(|| typed_token.strip_prefix("OAuth2:"))
                        .unwrap_or(typed_token)
                    && !host.is_empty()
                    && !token.is_empty()
                {
                    conf.tokens.insert(host.to_owned(), token.to_owned());
                }
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct HttpCredential {
    username:      String,
    authorization: String,
}

impl HttpCredential {
    fn new(username: String, secret: &str) -> Self {
        let raw = format!("{username}:{secret}");
        let authorization = format!("Basic {}", data_encoding::BASE64.encode(raw.as_bytes()));
        Self {
            username,
            authorization,
        }
    }

    pub(super) fn authorization(&self) -> &str {
        &self.authorization
    }
}

impl fmt::Debug for HttpCredential {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpCredential")
            .field("username", &self.username)
            .field("secret", &"<redacted>")
            .finish_non_exhaustive()
    }
}

fn http_credentials() -> &'static Mutex<HashMap<String, Option<HttpCredential>>> {
    static CREDENTIALS: OnceLock<Mutex<HashMap<String, Option<HttpCredential>>>> = OnceLock::new();
    CREDENTIALS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// the credentials to send a request for the repo at `repo` on `host` with
/// after a 401, in turn, each looked up only once the one before it is
/// refused: the one the repo took before, nix.conf's token or netrc's
/// login for the host, then what git's credential helpers give for the
/// repo. None for a repo that refused them all before in this run. They're
/// kept per repo, as a helper may answer each repo, or each port, of a host
/// with its own, as git asks it with the repo's url
pub(super) fn retry_credentials<'a>(
    host: &'a str,
    repo: &'a str,
) -> impl Iterator<Item = HttpCredential> + 'a {
    let cached = http_credentials()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&without_userinfo(repo))
        .cloned();
    let refused_all = matches!(cached, Some(None));
    (!refused_all)
        .then(move || {
            cached
                .flatten()
                .into_iter()
                .chain(iter::once_with(move || stored_credential(host)).flatten())
                .chain(iter::once_with(move || git_helper_credential(repo)).flatten())
        })
        .into_iter()
        .flatten()
}

/// what the repo at `repo` took, sent first from now on, or [`None`] when it
/// refused every credential, which then isn't sent or looked up again
pub(super) fn settle_http_credential(repo: &str, taken: Option<HttpCredential>) {
    http_credentials()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(without_userinfo(repo), taken);
}

fn stored_credential(host: &str) -> Option<HttpCredential> {
    #[cfg(test)]
    if let Some(seeded) = test_credential_override(host) {
        return Some(seeded);
    }
    token_or_netrc_credential(host)
}

/// git only asks a credential helper after a 401, so a helper login must not
/// displace a configured `http.extraHeader`
pub(super) fn token_or_netrc_credential(host: &str) -> Option<HttpCredential> {
    token_for_host(host)
        .map(|token| HttpCredential::new("oauth2".to_owned(), token))
        .or_else(|| netrc_credential(host))
}

// the git config a test's credential helper is in, none by default, so
// `git_helper_credential` runs no helper
#[cfg(test)]
thread_local! {
    pub(super) static TEST_GIT_CONFIG: RefCell<Option<PathBuf>> = const {
        RefCell::new(None)
    };
}

#[cfg(test)]
fn test_credential_override(host: &str) -> Option<HttpCredential> {
    TEST_CREDENTIALS.with_borrow(|seeded| seeded.get(host).cloned())
}

// credentials a test seeds for a host, kept to its thread, as tests share
// loopback hosts
#[cfg(test)]
thread_local! {
    static TEST_CREDENTIALS: RefCell<HashMap<String, HttpCredential>> =
        RefCell::new(HashMap::new());
}

#[cfg(test)]
pub(super) fn seed_resolvable_credential(host: &str, username: &str, secret: &str) {
    TEST_CREDENTIALS.with_borrow_mut(|seeded| {
        seeded.insert(
            host.to_owned(),
            HttpCredential::new(username.to_owned(), secret),
        );
    });
}

/// the credential [`resolve_http_credential`] found for the repo at `repo`
pub(super) fn cached_http_credential(repo: &str) -> Option<HttpCredential> {
    http_credentials()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(&without_userinfo(repo))
        .cloned()
        .flatten()
}

/// private servers often answer an anonymous request with 404, so both get
/// the hint, but only when nix has a netrc tack skipped
pub(super) fn with_netrc_hint(err: FetchError) -> FetchError {
    const HINT: &str = "nix's netrc-file is only read with TACK_NIX_CONF_TOKENS=1";
    match err {
        FetchError::Auth { what } if nix_netrc_skipped() => {
            FetchError::Auth {
                what: format!("{what} ({HINT})"),
            }
        },
        FetchError::NotFound { what } if nix_netrc_skipped() => {
            FetchError::NotFound {
                what: format!("{what} ({HINT})"),
            }
        },
        FetchError::Auth { .. }
        | FetchError::NotFound { .. }
        | FetchError::RateLimited { .. }
        | FetchError::Transport(_)
        | FetchError::SparseUnsupported(_)
        | FetchError::Decode { .. }
        | FetchError::Github(_)
        | FetchError::Gitlab(_)
        | FetchError::Forge(_) => err,
    }
}

fn nix_netrc_skipped() -> bool {
    if nix_conf_scrape_enabled() {
        return false;
    }
    let mut conf = NixConf::default();
    for file in nix_conf_files() {
        scrape_nix_conf(&file, &mut conf, 0);
    }
    conf.netrc_file
        .unwrap_or_else(|| PathBuf::from("/etc/nix/netrc"))
        .exists()
}

pub(super) fn netrc_credential_for_url(url: &str) -> Option<HttpCredential> {
    let host = credential_host(url)?;
    netrc_credential(&host)
}

fn netrc_credential(host: &str) -> Option<HttpCredential> {
    netrc_contents()
        .iter()
        .find_map(|contents| parse_netrc(contents, host))
}

fn netrc_contents() -> &'static [String] {
    static CONTENTS: OnceLock<Vec<String>> = OnceLock::new();
    CONTENTS.get_or_init(|| {
        let nix = nix_conf_scrape_enabled().then(|| {
            nix_conf()
                .netrc_file
                .clone()
                .unwrap_or_else(|| PathBuf::from("/etc/nix/netrc"))
        });
        let home = etcetera::home_dir()
            .ok()
            .filter(|_| !cfg!(test))
            .map(|dir| dir.join(".netrc"));
        nix.into_iter()
            .chain(home)
            .filter_map(|path| fs::read_to_string(path).ok())
            .collect()
    })
}

/// credentials are cached per host, so never send them in cleartext off this
/// machine. parsed as ureq dials it, gix reads `https://a?@b` as host `b`
pub(super) fn credential_host(url: &str) -> Option<String> {
    let uri = url.parse::<Uri>().ok()?;
    let host = uri.host()?;
    let loopback = host == "localhost"
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    (uri.scheme_str() == Some("https") || loopback).then(|| host.to_owned())
}

fn parse_netrc(contents: &str, host: &str) -> Option<HttpCredential> {
    const KEYWORDS: [&str; 6] = [
        "machine", "default", "login", "password", "account", "macdef",
    ];

    let mut tokens = netrc_tokens(contents).into_iter().peekable();
    let mut in_machine = false;
    let mut login: Option<String> = None;
    let mut password: Option<String> = None;
    while let Some(token) = tokens.next() {
        // a stanza missing a value must not swallow the next stanza's keyword
        let mut value = || tokens.next_if(|next| !KEYWORDS.contains(&next.as_str()));
        match token.as_str() {
            "machine" | "default" if in_machine => break,
            "machine" => in_machine = value().is_some_and(|name| name == host),
            "login" if in_machine => login = value(),
            "password" if in_machine => password = value(),
            _ => {},
        }
        if in_machine && login.is_some() && password.is_some() {
            break;
        }
    }
    Some(HttpCredential::new(login?, &password?))
}

fn netrc_tokens(contents: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut lines = contents.lines().peekable();
    while let Some(line) = lines.next() {
        for word in line.split_whitespace() {
            if word == "macdef" {
                while lines.peek().is_some_and(|next| !next.trim().is_empty()) {
                    lines.next();
                }
                lines.next();
                break;
            }
            tokens.push(word.to_owned());
        }
    }
    tokens
}

/// what git's credential helpers give for the repo at `repo`, asked as git
/// asks them, with the repo's url, so its scheme and port, and
/// `credential.useHttpPath` and config scoped to a url, apply as they do to
/// git. A helper may answer with a `host` or `url` of its own, a login
/// page's, say, which git ignores, and so does this: only its username and
/// password are read
fn git_helper_credential(repo: &str) -> Option<HttpCredential> {
    let mut command = Command::new("git");
    // tests never run the user's credential helpers, which may start agents,
    // prompt or hand a real credential to a test server, only one a test
    // configures
    #[cfg(test)]
    {
        let config = TEST_GIT_CONFIG.with_borrow(Clone::clone)?;
        if let Some(dir) = config.parent() {
            command.current_dir(dir);
        }
        command
            .env("GIT_CONFIG_GLOBAL", config)
            .env("GIT_CONFIG_NOSYSTEM", "1");
    }
    let mut child = command
        .args(["credential", "fill"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    {
        use std::io::Write as _;

        let mut stdin = child.stdin.take()?;
        write!(stdin, "url={repo}\n\n").ok()?;
    }
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    let mut username = None;
    let mut password = None;
    for line in stdout.lines() {
        if let Some(value) = line.strip_prefix("username=") {
            username = Some(value.to_owned());
        } else if let Some(value) = line.strip_prefix("password=") {
            password = Some(value.to_owned());
        }
    }
    Some(HttpCredential::new(username?, &password?))
}

fn fetch_warnings() -> &'static Mutex<BTreeSet<String>> {
    static WARNINGS: OnceLock<Mutex<BTreeSet<String>>> = OnceLock::new();
    WARNINGS.get_or_init(|| Mutex::new(BTreeSet::new()))
}

pub(super) fn record_fetch_warning(message: String) {
    fetch_warnings()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(message);
}

pub fn drain_fetch_warnings() -> Vec<String> {
    let mut guard = fetch_warnings()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // a warning may carry nix's or a remote's text, and a url's password
    mem::take(&mut *guard)
        .into_iter()
        .map(|warning| printable(&one_line(&warning)))
        .collect()
}

pub(super) fn record_token_hint(host: &str) {
    if env_flag_enabled(env::var("TACK_NO_TOKEN").ok().as_deref()) {
        return;
    }
    let remedy = match host {
        "github.com" => {
            "set GITHUB_TOKEN, GH_TOKEN, or TACK_NIX_CONF_TOKENS=1 to pull from nix.conf"
        },
        "gitlab.com" => "set GITLAB_TOKEN, or TACK_NIX_CONF_TOKENS=1 to pull from nix.conf",
        _ => "set nix.conf access-tokens and TACK_NIX_CONF_TOKENS=1",
    };
    record_fetch_warning(format!(
        "{host} failed without a token ({remedy}, or hide with TACK_NO_TOKEN=1)"
    ));
}

#[derive(Clone, Copy)]
pub(super) enum Credential {
    Token(&'static str),
    Anonymous,
}

pub(super) fn with_credential_fallback<T>(
    host: &str,
    allow_anon: bool,
    attempt: impl FnMut(Credential) -> FetchResult<T>,
) -> FetchResult<T> {
    run_credentials(token_for_host(host), host, allow_anon, attempt)
}

fn run_credentials<T>(
    token: Option<&'static str>,
    host: &str,
    allow_anon: bool,
    mut attempt: impl FnMut(Credential) -> FetchResult<T>,
) -> FetchResult<T> {
    let token_failure = match token {
        Some(value) => {
            match attempt(Credential::Token(value)) {
                Err(err) if err.is_credential_failure() => Some(err),
                result => return result,
            }
        },
        None => None,
    };
    if !allow_anon {
        return Err(token_failure.unwrap_or_else(|| {
            FetchError::Auth {
                what: format!("{host}: no usable credentials"),
            }
        }));
    }
    match attempt(Credential::Anonymous) {
        Err(anon_failure) => {
            if token.is_none() && anon_failure.is_credential_failure() {
                record_token_hint(host);
            }
            Err(most_actionable(token_failure, anon_failure))
        },
        result => result,
    }
}

fn most_actionable(token_failure: Option<FetchError>, anon_failure: FetchError) -> FetchError {
    match token_failure {
        Some(failure @ FetchError::Auth { .. }) => failure,
        _ => anon_failure,
    }
}

#[cfg(test)]
#[path = "auth_tests.rs"]
mod tests;
