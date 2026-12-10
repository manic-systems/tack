// SPDX-License-Identifier: EUPL-1.2

use std::{
    collections::HashSet,
    env,
    fs::{
        self,
        File,
        TryLockError,
    },
    path::{
        Path,
        PathBuf,
    },
};

use etcetera::{
    BaseStrategy as _,
    choose_base_strategy,
};
use misstep::Result;

use super::{
    History,
    View,
    capture_external,
    gc,
    now,
    restore::{
        restore,
        sweep_left_over,
    },
    snapshot::{
        Snapshot,
        StoredEntry,
        StoredHistory,
        content_key,
        legacy_content_key,
        persist,
        sweep,
    },
    view,
};
use crate::project::{
    self,
    Project,
};

pub struct HistoryStore {
    dir: PathBuf,
}

pub struct RecordedRun {
    pub result:            Result<()>,
    pub captured_external: bool,
    pub history_error:     Option<misstep::Report>,
}

impl HistoryStore {
    #[cfg(test)]
    pub(super) const fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn for_project(project: &Project) -> Self {
        Self {
            dir: store_dir(project),
        }
    }

    pub fn state_dir(&self) -> &Path {
        &self.dir
    }

    pub fn record(&self, label: &str, pre: Snapshot, post: Snapshot) -> Result<bool> {
        self.record_inner(label, pre, post)
    }

    /// held for a whole command, since two runs reading and writing the same
    /// pins.toml and lock would each drop the other's edits
    pub fn exclusive(&self) -> Result<File> {
        fs::create_dir_all(&self.dir)?;
        let file = File::create(self.dir.join("lock"))?;
        match file.try_lock() {
            Ok(()) => {},
            Err(TryLockError::WouldBlock) => {
                eprintln!("tack: waiting for another tack command on this project");
                file.lock()?;
            },
            Err(TryLockError::Error(err)) => return Err(err.into()),
        }
        Ok(file)
    }

    pub fn record_run<F>(&self, project: &Project, label: &str, run: F) -> RecordedRun
    where
        F: FnOnce() -> Result<()>,
    {
        let held = self.exclusive();
        if let Err(err) = held {
            return RecordedRun {
                result:            Err(err),
                captured_external: false,
                history_error:     None,
            };
        }
        sweep_left_over(project);
        let pre = Snapshot::capture(project);
        let result = run();
        let post = Snapshot::capture(project);
        let recorded = self.record(label, pre, post);
        let (captured_external, history_error) = match recorded {
            Ok(captured_external) => (captured_external, None),
            Err(err) => (false, Some(err)),
        };
        RecordedRun {
            result,
            captured_external,
            history_error,
        }
    }

    fn record_inner(&self, label: &str, pre: Snapshot, post: Snapshot) -> Result<bool> {
        if pre == post {
            return Ok(false);
        }
        let ts = now();
        let mut history = self.load();

        let captured_edit = if history.entries.is_empty() {
            history
                .entries
                .push(pre.into_entry("(initial)".to_owned(), ts));
            history.cursor = 0;
            false
        } else {
            capture_external(&mut history, &pre, ts)
        };

        history.entries.truncate(history.cursor + 1);

        if !post.matches_entry(&history.entries[history.cursor]) {
            history.entries.push(post.into_entry(label.to_owned(), ts));
            history.cursor += 1;
        }

        gc(&mut history, ts);
        self.save(&history)?;
        Ok(captured_edit)
    }

    pub fn undo(&self, project: &Project) -> Result<Option<View>> {
        let _held = self.exclusive()?;
        sweep_left_over(project);
        let mut history = self.load();
        let captured = capture_external(&mut history, &Snapshot::capture(project), now());
        if !captured && history.cursor == 0 {
            return Ok(None);
        }
        if history.cursor > 0 {
            history.cursor -= 1;
            restore(project, &history.entries[history.cursor])?;
        }
        self.save(&history)?;
        Ok(Some(view(&history)))
    }

    pub fn redo(&self, project: &Project) -> Result<Option<View>> {
        let _held = self.exclusive()?;
        sweep_left_over(project);
        let mut history = self.load();
        if capture_external(&mut history, &Snapshot::capture(project), now()) {
            self.save(&history)?;
            return Ok(None);
        }
        if history.entries.is_empty() || history.cursor + 1 >= history.entries.len() {
            return Ok(None);
        }
        history.cursor += 1;
        restore(project, &history.entries[history.cursor])?;
        self.save(&history)?;
        Ok(Some(view(&history)))
    }

    pub fn list(&self) -> Option<View> {
        let history = self.load();
        if history.entries.is_empty() {
            return None;
        }
        Some(view(&history))
    }

    fn manifest_path(&self) -> PathBuf {
        self.dir.join("history.json")
    }

    fn snapshots_dir(&self) -> PathBuf {
        self.dir.join("snapshots")
    }

    fn load(&self) -> History {
        let Ok(raw) = fs::read_to_string(self.manifest_path()) else {
            return History::empty();
        };
        let Ok(stored) = serde_json::from_str::<StoredHistory>(&raw) else {
            return History::empty();
        };
        let (cursor, stored_entries) = stored.into_parts();
        let snaps = self.snapshots_dir();
        let mut entries = Vec::with_capacity(stored_entries.len());
        for value in stored_entries {
            if let Some(entry) = value.resolve(&snaps) {
                entries.push(entry);
            }
        }

        let clamped = cursor.min(entries.len().saturating_sub(1));
        History {
            cursor: clamped,
            entries,
        }
    }

    fn save(&self, history: &History) -> Result<()> {
        let snaps = self.snapshots_dir();
        fs::create_dir_all(&snaps)?;

        let mut referenced = HashSet::new();
        let mut entries = Vec::with_capacity(history.entries.len());
        for entry in &history.entries {
            entries.push(StoredEntry::new(
                entry.label.clone(),
                entry.ts,
                persist(&snaps, entry.toml.as_deref(), &mut referenced)?,
                persist(&snaps, entry.lock.as_deref(), &mut referenced)?,
                persist(&snaps, entry.resolver.as_deref(), &mut referenced)?,
                persist(&snaps, entry.files.as_deref(), &mut referenced)?,
            ));
        }
        let doc = StoredHistory::new(history.cursor, entries);
        let mut json = serde_json::to_string_pretty(&doc)?;
        json.push('\n');

        let path = self.manifest_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        project::write_atomic(&path, &json)?;
        sweep(&snaps, &referenced);
        Ok(())
    }
}

fn store_dir(project: &Project) -> PathBuf {
    let base = choose_base_strategy().map_or_else(
        |_| PathBuf::from(".tack-state"),
        |dirs| dirs.state_dir().unwrap_or_else(|| dirs.data_dir()),
    );
    store_dir_in(&base.join("tack"), project.dir())
}

/// the project's history under `root`, keyed by the project's canonical
/// path, so every spelling of it, `./` or a symlink, shares one history and
/// one lock; a history kept under the path as spelled, as tack kept it
/// before, or under the legacy key, moves there
pub(super) fn store_dir_in(root: &Path, project: &Path) -> PathBuf {
    let spelled = absolute(project);
    let stable = root.join(content_key(&canonical(&spelled)));
    if stable.exists() {
        return stable;
    }
    let keyed = |key: String| root.join(key);
    for earlier in [
        keyed(content_key(&spelled.to_string_lossy())),
        keyed(legacy_content_key(&spelled.to_string_lossy())),
    ] {
        if earlier.exists() {
            return if fs::rename(&earlier, &stable).is_ok() {
                stable
            } else {
                earlier
            };
        }
    }
    stable
}

fn absolute(project: &Path) -> PathBuf {
    if project.is_absolute() {
        project.to_path_buf()
    } else {
        env::current_dir().map_or_else(|_| project.to_path_buf(), |cwd| cwd.join(project))
    }
}

/// the path with its symlinks and `.`/`..` resolved as far as it exists, and
/// the rest, a project `init` hasn't made yet, taken lexically
fn canonical(path: &Path) -> String {
    let mut rest = Vec::new();
    let mut existing = path;
    let resolved = loop {
        if let Ok(found) = existing.canonicalize() {
            break found;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name.to_owned());
                existing = parent;
            },
            _ => break existing.to_path_buf(),
        }
    };
    let mut out = resolved;
    for name in rest.into_iter().rev() {
        match name.to_str() {
            Some(".") => {},
            Some("..") => {
                out.pop();
            },
            _ => out.push(name),
        }
    }
    out.to_string_lossy().into_owned()
}
