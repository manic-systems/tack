// SPDX-License-Identifier: EUPL-1.2

use std::{
    fs,
    os::unix::fs::symlink,
    path::Path,
};

use super::{
    HistoryStore,
    Snapshot,
    restore::{
        CRASH_AT,
        steps_taken,
    },
    snapshot::content_key,
    store::store_dir_in,
};
use crate::project::Project;

fn store(dir: &Path) -> HistoryStore {
    HistoryStore::at(dir.to_path_buf())
}

fn write(project: &Project, toml: &str) {
    fs::write(project.pins_path(), toml).unwrap();
    fs::write(project.lock_path(), "{}\n").unwrap();
}

fn read(project: &Project) -> String {
    fs::read_to_string(project.pins_path()).unwrap()
}

fn run(project: &Project, store: &HistoryStore, label: &str, toml: &str) {
    let pre = Snapshot::capture(project);
    write(project, toml);
    let post = Snapshot::capture(project);
    store.record(label, pre, post).unwrap();
}

#[test]
fn undo_then_redo_round_trips_state() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let project = Project::at(dir.to_path_buf());
    let store = store(dir);
    write(&project, "v1\n");
    run(&project, &store, "a", "v2\n");
    run(&project, &store, "b", "v3\n");

    store.undo(&project).unwrap();
    assert_eq!(read(&project), "v2\n");
    store.undo(&project).unwrap();
    assert_eq!(read(&project), "v1\n");
    store.redo(&project).unwrap();
    assert_eq!(read(&project), "v2\n");
    store.redo(&project).unwrap();
    assert_eq!(read(&project), "v3\n");
}

#[test]
fn undo_preserves_external_edits_as_redo_state() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let project = Project::at(dir.to_path_buf());
    let store = store(dir);
    write(&project, "v1\n");
    run(&project, &store, "a", "v2\n");

    write(&project, "manual\n");
    store.undo(&project).unwrap();
    assert_eq!(read(&project), "v2\n");

    store.redo(&project).unwrap();
    assert_eq!(read(&project), "manual\n");
}

/// every spelling of a project shares one history, and so one lock, and
/// a history kept under the path as spelled moves to the canonical one
#[test]
fn every_spelling_of_a_project_shares_its_history() {
    let tmp = tempfile::tempdir().unwrap();
    let base = tmp.path().canonicalize().unwrap();
    let root = base.join("state");
    let tack = base.join("proj/.tack");
    fs::create_dir_all(&tack).unwrap();
    fs::create_dir_all(base.join("proj/sub")).unwrap();
    symlink(base.join("proj"), base.join("link")).unwrap();
    let canonical = store_dir_in(&root, &tack);
    for spelling in [
        base.join("proj/./.tack"),
        base.join("link/.tack"),
        base.join("proj/sub/../.tack"),
    ] {
        assert_eq!(
            store_dir_in(&root, &spelling),
            canonical,
            "{}",
            spelling.display()
        );
    }
    // a project init hasn't made yet keys as it will once made
    let fresh = base.join("link/new/.tack");
    assert_eq!(
        store_dir_in(&root, &fresh),
        store_dir_in(&root, &base.join("proj/new/.tack"))
    );

    // a history under the old key of a spelling moves to the canonical one
    let spelled = base.join("link/.tack");
    let old = root.join(content_key(&spelled.to_string_lossy()));
    fs::create_dir_all(&old).unwrap();
    fs::write(old.join("history.json"), "{}").unwrap();
    assert_eq!(store_dir_in(&root, &spelled), canonical);
    assert!(canonical.join("history.json").exists() && !old.exists());
}

/// an undo killed at any step of its restore leaves every state file in
/// place and whole, old or new, never missing, and the next run sweeps the
/// backups and temp files it left
#[test]
fn an_undo_killed_part_way_leaves_no_state_file_missing() {
    let mut crashed = 0_usize;
    for at in 0.. {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let project = Project::at(dir.to_path_buf());
        let store = store(&dir.join("state"));
        fs::write(project.resolver_path(), "resolver\n").unwrap();
        write(&project, "v1\n");
        run(&project, &store, "a", "v2\n");

        CRASH_AT.set(Some(at));
        let undone = store.undo(&project);
        CRASH_AT.set(None);
        if undone.is_ok() {
            assert_eq!(read(&project), "v1\n");
            assert!(at > 0 && at == steps_taken(), "{at}");
            break;
        }
        crashed += 1;
        for path in [
            project.pins_path(),
            project.lock_path(),
            project.resolver_path(),
        ] {
            assert!(path.exists(), "step {at}: {} missing", path.display());
        }
        assert!(["v1\n", "v2\n"].contains(&read(&project).as_str()), "{at}");
        assert_eq!(
            fs::read_to_string(project.resolver_path()).unwrap(),
            "resolver\n"
        );

        store.undo(&project).unwrap();
        let mut left: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            ["default.nix", "pins.lock.json", "pins.toml", "state"],
            "{at}"
        );
    }
    assert!(crashed >= 6, "{crashed}");
}
