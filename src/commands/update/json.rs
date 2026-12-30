use std::io::{
    self,
    Write as _,
};

use misstep::Result;
use serde::Serialize;

use crate::{
    fetch::{
        BranchComparison,
        CommitLog,
        CompareStatus,
    },
    report::{
        LookOutcome,
        LookReport,
        PinLook,
        PullPatch,
        PullStatus,
    },
};

#[derive(Serialize)]
struct Report<'a> {
    pins:     Vec<Pin<'a>>,
    warnings: &'a [String],
}

#[derive(Serialize)]
struct Pin<'a> {
    name:    &'a str,
    #[serde(flatten)]
    outcome: Outcome<'a>,
    #[serde(skip_serializing_if = "Option::is_none")]
    log:     Option<Log<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pulls:   Vec<Pull<'a>>,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Outcome<'a> {
    Unchanged,
    Updated {
        #[serde(skip_serializing_if = "Option::is_none")]
        old:        Option<&'a str>,
        new:        &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        comparison: Option<&'static str>,
    },
    Tagged {
        #[serde(skip_serializing_if = "Option::is_none")]
        old:        Option<&'a str>,
        new:        &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        comparison: Option<&'static str>,
    },
    Skipped {
        reason: &'a str,
    },
    Failed {
        error: &'a str,
    },
}

#[derive(Serialize)]
struct Log<'a> {
    ahead:   u64,
    behind:  u64,
    total:   usize,
    commits: Vec<Commit<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    base:    Option<Commit<'a>>,
}

#[derive(Serialize)]
struct Commit<'a> {
    rev:     &'a str,
    subject: &'a str,
}

#[derive(Serialize)]
struct Pull<'a> {
    source:    &'a str,
    reference: String,
    status:    &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    checked:   Option<bool>,
}

impl<'a> From<&'a LookReport> for Report<'a> {
    fn from(report: &'a LookReport) -> Self {
        Self {
            pins:     report.pins.iter().map(Pin::from).collect(),
            warnings: &report.warnings,
        }
    }
}

impl<'a> From<&'a PinLook> for Pin<'a> {
    fn from(pin: &'a PinLook) -> Self {
        Self {
            name:    &pin.name,
            outcome: (&pin.outcome).into(),
            log:     pin.log.as_ref().map(Log::from),
            pulls:   pin.pulls.iter().map(Pull::from).collect(),
        }
    }
}

#[expect(
    clippy::pattern_type_mismatch,
    reason = "matches an outcome behind a reference"
)]
impl<'a> From<&'a LookOutcome> for Outcome<'a> {
    fn from(outcome: &'a LookOutcome) -> Self {
        match outcome {
            LookOutcome::Unchanged => Self::Unchanged,
            LookOutcome::Updated {
                old,
                new,
                comparison,
            } => {
                Self::Updated {
                    old:        old.as_deref(),
                    new:        new.as_str(),
                    comparison: comparison_label(*comparison),
                }
            },
            LookOutcome::Tagged(moved) => {
                Self::Tagged {
                    old:        moved.old.as_deref(),
                    new:        moved.new.as_str(),
                    comparison: comparison_label(moved.comparison),
                }
            },
            LookOutcome::Skipped(reason) => {
                Self::Skipped {
                    reason: reason.as_str(),
                }
            },
            LookOutcome::Failed(error) => {
                Self::Failed {
                    error: error.as_str(),
                }
            },
        }
    }
}

impl<'a> From<&'a CommitLog> for Log<'a> {
    fn from(log: &'a CommitLog) -> Self {
        Self {
            ahead:   log.ahead,
            behind:  log.behind,
            total:   log.total,
            commits: log.fresh.iter().map(Commit::from).collect(),
            base:    log.base.as_ref().map(Commit::from),
        }
    }
}

impl<'a> From<&'a (String, String)> for Commit<'a> {
    fn from(entry: &'a (String, String)) -> Self {
        Self {
            rev:     &entry.0,
            subject: &entry.1,
        }
    }
}

impl<'a> From<&'a PullPatch> for Pull<'a> {
    fn from(pull: &'a PullPatch) -> Self {
        let (status, checked) = match pull.status {
            PullStatus::Landed => ("landed", None),
            PullStatus::Merged { checked } => ("merged", Some(checked)),
            PullStatus::Closed => ("closed", None),
            PullStatus::Changed => ("changed", None),
        };
        Self {
            source: &pull.source,
            reference: pull.reference.to_string(),
            status,
            checked,
        }
    }
}

fn comparison_label(comparison: BranchComparison) -> Option<&'static str> {
    match comparison.status {
        Some(CompareStatus::Ahead) => Some("ahead"),
        Some(CompareStatus::Behind) => Some("behind"),
        Some(CompareStatus::Diverged) => Some("diverged"),
        Some(CompareStatus::Identical) => Some("identical"),
        None => comparison.expected.then_some("unverified"),
    }
}

pub(super) fn print(report: &LookReport) -> Result<()> {
    let mut stdout = io::stdout().lock();
    let result = serde_json::to_writer_pretty(&mut stdout, &Report::from(report))
        .map_err(io::Error::from)
        .and_then(|()| writeln!(stdout));
    match result {
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
        other => other.map_err(Into::into),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::report::{
        Dates,
        LookOutcome,
        LookReport,
        PatchRef,
        PinLook,
        PullPatch,
        PullStatus,
        TagMove,
    };

    #[test]
    fn serializes_report() {
        let report = LookReport {
            pins:     vec![
                PinLook {
                    name:    "nixpkgs".to_owned(),
                    outcome: LookOutcome::Updated {
                        old:        Some("abc".to_owned()),
                        new:        "def".to_owned(),
                        comparison: BranchComparison::verified(CompareStatus::Ahead),
                    },
                    log:     Some(CommitLog {
                        fresh:  vec![("def".to_owned(), "new thing".to_owned())],
                        base:   Some(("abc".to_owned(), "old thing".to_owned())),
                        total:  3,
                        ahead:  3,
                        behind: 0,
                    }),
                    pulls:   vec![PullPatch {
                        source:    "https://example.test/pull/1.diff".to_owned(),
                        reference: PatchRef::PullRequest(1),
                        status:    PullStatus::Merged { checked: false },
                    }],
                },
                PinLook {
                    name:    "release".to_owned(),
                    outcome: LookOutcome::Tagged(TagMove {
                        old:        Some("v1.0".to_owned()),
                        new:        "v1.1".to_owned(),
                        comparison: BranchComparison::default(),
                        dates:      Dates::default(),
                        signed_by:  None,
                    }),
                    log:     None,
                    pulls:   Vec::new(),
                },
                PinLook {
                    name:    "local".to_owned(),
                    outcome: LookOutcome::Skipped("local path".to_owned()),
                    log:     None,
                    pulls:   Vec::new(),
                },
            ],
            warnings: vec!["be careful".to_owned()],
        };
        assert_eq!(
            serde_json::to_value(Report::from(&report)).unwrap(),
            json!({
                "pins": [
                    {
                        "name": "nixpkgs",
                        "status": "updated",
                        "old": "abc",
                        "new": "def",
                        "comparison": "ahead",
                        "log": {
                            "ahead": 3_u64,
                            "behind": 0_u64,
                            "total": 3_usize,
                            "commits": [{ "rev": "def", "subject": "new thing" }],
                            "base": { "rev": "abc", "subject": "old thing" },
                        },
                        "pulls": [
                            {
                                "source": "https://example.test/pull/1.diff",
                                "reference": "PR #1",
                                "status": "merged",
                                "checked": false,
                            },
                        ],
                    },
                    {
                        "name": "release",
                        "status": "tagged",
                        "old": "v1.0",
                        "new": "v1.1",
                    },
                    {
                        "name": "local",
                        "status": "skipped",
                        "reason": "local path",
                    },
                ],
                "warnings": ["be careful"],
            })
        );
    }
}
