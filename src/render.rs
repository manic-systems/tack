// SPDX-License-Identifier: EUPL-1.2

use std::fmt;

use jiff::Timestamp;
use toml_edit::{
    Array,
    Key,
    Value,
};

use crate::{
    history,
    lock::LockedNode,
    report::{
        CollapsedFollow,
        DedupReport,
        Mark,
    },
    scan_diagnostic::ScanDiagnostic,
    style::{
        Sgr,
        Style,
    },
};

const MAX_SOURCES: usize = 5;

pub fn short(full: &str) -> String {
    fn trim(seg: &str) -> &str {
        let str = seg.split('?').next().unwrap_or(seg);
        str.split('#').next().unwrap_or(str)
    }
    let shown = without_userinfo(full);
    let rev = shown.as_str();
    if rev.starts_with("file://") {
        return file_label(rev);
    }
    if rev.contains("://") {
        let segs = rev
            .split_once("://")
            .map_or("", |x| x.1)
            .split('/')
            .filter(|seg| !seg.is_empty())
            .collect::<Vec<&str>>();

        let pick = match segs.len() {
            0 => None,
            1 => Some(trim(segs[0])),
            n => Some(trim(segs[n - 2])),
        };

        if let Some(seg) = pick {
            // keep `nixos-26.11pre1079315` whole, the cut made every release
            // alike
            let release = seg
                .rsplit_once('.')
                .filter(|&(_, suffix)| {
                    suffix.len() >= 7 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
                })
                .map(|(name, _)| name);
            return release.map_or_else(|| seg.chars().take(16).collect(), str::to_owned);
        }
    }
    if let Some(b64) = rev.strip_prefix("sha256-") {
        return format!("sha256-{}", b64.chars().take(12).collect::<String>());
    }
    if rev.starts_with('/') || rev.starts_with("./") || rev.starts_with("../") {
        return rev.to_owned();
    }
    rev.chars().take(7).collect()
}

/// `YYYY-MM-DD` in UTC, empty for an epoch [`Timestamp`] can't represent
pub fn date(epoch: u64) -> String {
    i64::try_from(epoch)
        .ok()
        .and_then(|seconds| Timestamp::from_second(seconds).ok())
        .map(|timestamp| timestamp.strftime("%F").to_string())
        .unwrap_or_default()
}

/// `text` with the userinfo of every url in it taken out, so a password or a
/// token written into a url never reaches the terminal: `https://me:pw@host`
/// shows as `https://host`
pub fn without_userinfo(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + 3);
        shown.push_str(before);
        let end = after
            .find(|ch: char| {
                matches!(ch, '/' | '?' | '#' | '\'' | '"' | '`' | '>') || ch.is_whitespace()
            })
            .unwrap_or(after.len());
        let (authority, tail) = after.split_at(end);
        shown.push_str(
            authority
                .rsplit_once('@')
                .map_or(authority, |(_, host)| host),
        );
        rest = tail;
    }
    shown.push_str(rest);
    shown
}

/// strips control, bidi and invisible format characters, so text an upstream
/// controls cannot carry escapes a terminal would act on or reorder what
/// follows it, and any url's userinfo ([`without_userinfo`])
pub fn printable(text: &str) -> String {
    without_userinfo(text).replace(
        |ch: char| {
            ch.is_control()
                || matches!(
                    ch,
                    '\u{061C}'
                        | '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2060}'..='\u{2064}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{FEFF}'
                )
        },
        "",
    )
}

/// what `tack add` says it locked: a `file` pin by [`file_label`], whose
/// url says more than its identity's
pub fn added_identity(node: &LockedNode, identity: &str) -> String {
    if let LockedNode::File { ref url, .. } = *node {
        return format!("NEW -> {}", file_label(url));
    }
    local_path_identity(identity).map_or_else(
        || format!("NEW -> {}", short(identity)),
        |path| format!("LOCAL -> {path}"),
    )
}

/// a `file` pin's url as a person knows it: the empty file flakes use as a
/// placeholder by its whole url, any other by its file name, without a
/// store path's hash
pub fn file_label(url: &str) -> String {
    let shown = without_userinfo(url);
    let path = shown.split(['?', '#']).next().unwrap_or_default();
    if path == "file:///dev/null" {
        return printable(path);
    }
    let name = path.rsplit('/').find(|seg| !seg.is_empty()).unwrap_or(path);
    let in_store = path
        .strip_prefix("file:///nix/store/")
        .is_some_and(|rest| !rest.contains('/'));
    let unhashed = name
        .split_once('-')
        .filter(|&(hash, _)| in_store && hash.len() == 32)
        .map_or(name, |(_, rest)| rest);
    printable(unhashed)
}

pub fn display_identity(identity: &str) -> String {
    local_path_identity(identity).map_or_else(|| short(identity), str::to_owned)
}

pub fn local_path_identity(identity: &str) -> Option<&str> {
    if identity.starts_with('/') || identity.starts_with("./") || identity.starts_with("../") {
        return Some(identity);
    }
    let rest = identity.strip_prefix("path:")?;
    let (without_entries, entries) = rest.rsplit_once(':')?;
    let (without_size, size) = without_entries.rsplit_once(':')?;
    let (path, mtime) = without_size.rsplit_once(':')?;
    (entries.parse::<u64>().is_ok() && size.parse::<u64>().is_ok() && mtime.parse::<i64>().is_ok())
        .then_some(path)
}

pub fn source_label(path: &[String]) -> String {
    if path.is_empty() {
        "top".into()
    } else {
        printable(&path.join(" > "))
    }
}

pub fn scan_diagnostic(diagnostic: &ScanDiagnostic) -> String {
    scan_error(diagnostic.path(), &diagnostic.to_string())
}

pub fn scan_error(path: &[String], err: &str) -> String {
    format!("scan {}: {}", source_label(path), printable(err))
}

pub fn render_window(view: &history::View) {
    let lo = view.cursor.saturating_sub(1);
    let hi = (view.cursor + 1).min(view.rows.len().saturating_sub(1));
    render(view, lo, hi);
}

pub fn render(view: &history::View, lo: usize, hi: usize) {
    let now = history::now();
    let times = (lo..=hi)
        .map(|idx| history::rel_time(now, view.rows[idx].ts))
        .collect::<Vec<String>>();
    let width = times.iter().map(String::len).max().unwrap_or(0);
    for idx in (lo..=hi).rev() {
        let marker = if idx == view.cursor { '>' } else { ' ' };
        let when = &times[idx - lo];
        println!("{marker} {when:width$}  {}", view.rows[idx].label);
    }
}

pub fn print_report(report: &DedupReport) {
    if report.groups.is_empty() {
        println!("no duplicate inputs found");
        return;
    }
    let style = Style::stdout();

    for group in &report.groups {
        println!("\n{}  x{}", printable(&group.id), group.count);

        let rw = group
            .revs
            .iter()
            .map(|rev| printable(&short(&rev.rev)).len())
            .max()
            .unwrap_or(0);
        let nw = group
            .revs
            .iter()
            .flat_map(|rev| rev.names.iter().map(|name| name.name.len()))
            .max()
            .unwrap_or(0);
        let marks = group
            .revs
            .iter()
            .map(|rev| RenderedMark::new(rev.mark, style))
            .collect::<Vec<_>>();
        let mw = marks.iter().map(|mark| mark.width).max().unwrap_or(1);

        for (rev, mark) in group.revs.iter().zip(marks) {
            let rendered_rev = printable(&short(&rev.rev));
            let mark_on = format!("{mark}{}", " ".repeat(mw - mark.width));
            let blank = " ".repeat(mw);
            for name in &rev.names {
                let shown = name.sources.len().min(MAX_SOURCES);
                for (idx, source_path) in name.sources.iter().take(shown).enumerate() {
                    let rev_cell = if idx == 0 { rendered_rev.as_str() } else { "" };
                    let mark_cell = if idx == 0 {
                        mark_on.as_str()
                    } else {
                        blank.as_str()
                    };
                    let name_cell = if idx == 0 {
                        printable(&name.name)
                    } else {
                        String::new()
                    };
                    let rendered_source = source_label(source_path);
                    println!("  {rev_cell:rw$} {mark_cell} {name_cell:nw$}  {rendered_source}");
                }
                if name.sources.len() > shown {
                    let extra = name.sources.len() - shown;
                    println!(
                        "  {empty:rw$} {blank} {empty:nw$}  ...{extra} more",
                        empty = ""
                    );
                }
            }
        }
    }

    if report.follows.is_empty() {
        return;
    }
    let pin_lines = report.follows.pin.collapsed();
    let auto_lines = report.follows.auto.collapsed();
    let kw = pin_lines
        .iter()
        .chain(auto_lines.iter())
        .map(|line| follow_key(line).chars().count())
        .max()
        .unwrap_or(0);
    println!("\nshare via [all_follow] in pins.toml:");
    for line in &pin_lines {
        let key = follow_key(line);
        let rhs = follow_rhs(line);
        println!("  {key:kw$} = {rhs}");
    }
    if !auto_lines.is_empty() {
        if !pin_lines.is_empty() {
            println!();
        }
        println!("  # auto-dedup (no top-level pin needed):");
        for line in &auto_lines {
            let key = follow_key(line);
            let rhs = follow_rhs(line);
            println!("  {key:kw$} = {rhs}");
        }
    }
    if !report.follows.conflicts.is_empty() {
        if !pin_lines.is_empty() || !auto_lines.is_empty() {
            println!();
        }
        for name in &report.follows.conflicts {
            let key = Key::new(name.as_str());
            println!("  # {key}: reachable from several sources, pick a target by hand");
        }
    }
}

struct RenderedMark {
    text:  String,
    width: usize,
}

impl RenderedMark {
    fn new(mark: Mark, style: Style) -> Self {
        const APPROX: &str = "~";
        let paint = |sgr: Sgr, body: &str| style.paint(sgr, body);
        let (text, width) = match mark {
            Mark::Base => (paint(Sgr::Cyan, "="), 1),
            Mark::Ahead => (paint(Sgr::Green, "\u{2191}"), 1),
            Mark::Behind => (paint(Sgr::Yellow, "\u{2193}"), 1),
            Mark::Diverged => {
                (
                    format!(
                        "{}{}",
                        paint(Sgr::Green, "\u{2191}"),
                        paint(Sgr::Yellow, "\u{2193}")
                    ),
                    2,
                )
            },
            Mark::DatedNewer => {
                (
                    format!(
                        "{}{}",
                        paint(Sgr::Green, "\u{2191}"),
                        paint(Sgr::Cyan, APPROX)
                    ),
                    2,
                )
            },
            Mark::DatedOlder => {
                (
                    format!(
                        "{}{}",
                        paint(Sgr::Yellow, "\u{2193}"),
                        paint(Sgr::Cyan, APPROX)
                    ),
                    2,
                )
            },
            Mark::DatedEqual => (paint(Sgr::Cyan, APPROX), 1),
            Mark::Unknown => (" ".to_owned(), 1),
        };
        Self { text, width }
    }
}

impl fmt::Display for RenderedMark {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

// names come from remote lockfiles, and the block is advertised as pasteable
fn follow_key(follow: &CollapsedFollow) -> String {
    let name = match *follow {
        CollapsedFollow::Single { ref alias, .. } => alias,
        CollapsedFollow::Group { ref target, .. } => target,
    };
    Key::new(name.as_str()).to_string()
}

fn follow_rhs(follow: &CollapsedFollow) -> String {
    match *follow {
        CollapsedFollow::Single { ref target, .. } => Value::from(target.as_str()).to_string(),
        CollapsedFollow::Group { ref aliases, .. } => {
            aliases
                .iter()
                .map(String::as_str)
                .collect::<Array>()
                .to_string()
        },
    }
}

/// `word` quoted for a shell when it carries anything a shell would act on
pub fn shell_word(word: &str) -> String {
    let plain = word
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || b"-_./:@%+=,".contains(&byte));
    if plain {
        word.to_owned()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

#[cfg(test)]
#[path = "render_tests.rs"]
mod tests;
