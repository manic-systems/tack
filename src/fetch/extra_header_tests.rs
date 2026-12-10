// SPDX-License-Identifier: EUPL-1.2

use std::str::FromStr as _;

use gix::config::File;

use super::{
    Reach,
    rewrite,
    rewrites_of,
    rules_of,
    select,
};

const NONE: [&str; 0] = [];

fn headers(config: &str, url: &str, reach: Reach) -> Vec<String> {
    let file = File::from_str(config).unwrap();
    select(&rules_of(&file, true), url, reach)
        .iter()
        .map(|header| format!("{}: {}", header.name, header.value.to_str().unwrap()))
        .collect()
}

#[test]
fn matches_git_ranking_of_scoped_and_bare_sections() {
    let config = r#"
[http]
    extraHeader = X-Global: g
[http "https://example.com/"]
    extraHeader = X-Host: h
    extraHeader = X-Two: 2
[http "https://*.com/o"]
    extraHeader = X-Wild: w
[http]
    extraHeader = X-Late: l
"#;
    assert_eq!(
        headers(config, "https://example.com/o/r", Reach::GitTransport),
        ["x-global: g", "x-host: h", "x-two: 2"]
    );
    assert_eq!(headers(config, "https://example.com/o/r", Reach::Scoped), [
        "x-host: h",
        "x-two: 2"
    ]);
    assert_eq!(
        headers(config, "https://other.org/o/r", Reach::GitTransport),
        ["x-global: g", "x-late: l"]
    );
    assert_eq!(
        headers(config, "https://other.org/o/r", Reach::Scoped),
        NONE
    );
}

/// a url is fetched where git's `url.<base>.insteadOf` sends it, by the
/// longest prefix it starts with
#[test]
fn a_url_is_fetched_where_insteadof_sends_it() {
    let config = File::from_str(
        r#"
[url "https://oauth2:TOKEN@gitlab.com/"]
    insteadOf = https://gitlab.com/
[url "https://mirror.example/"]
    insteadOf = https://gitlab.com/big/
    insteadOf = gl:
"#,
    )
    .unwrap();
    let rows = rewrites_of(&config, true);
    assert_eq!(
        rewrite(&rows, "https://gitlab.com/o/r"),
        "https://oauth2:TOKEN@gitlab.com/o/r"
    );
    assert_eq!(
        rewrite(&rows, "https://gitlab.com/big/r"),
        "https://mirror.example/r"
    );
    assert_eq!(rewrite(&rows, "gl:o/r"), "https://mirror.example/o/r");
    assert_eq!(
        rewrite(&rows, "https://github.com/o/r"),
        "https://github.com/o/r"
    );
}
