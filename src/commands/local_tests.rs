// SPDX-License-Identifier: EUPL-1.2

use super::*;

#[test]
fn relative_path_pins_resolve_against_the_tack_dir() {
    let relative = LockedNode::new_path("../c", None);
    let absolute = LockedNode::new_path("/elsewhere/c", None);
    let tack_dir = Path::new("/p/.tack");

    assert_eq!(
        path_pin_root(&relative, tack_dir).unwrap(),
        Path::new("/p/.tack/../c")
    );
    assert_eq!(
        path_pin_root(&absolute, tack_dir).unwrap(),
        Path::new("/elsewhere/c")
    );
}

#[test]
fn reads_stay_inside_the_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let tree = tmp.path().join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("sub/flake.lock"), "inside").unwrap();
    fs::write(tmp.path().join("flake.lock"), "outside").unwrap();

    assert_eq!(
        read_in_tree(&tree, "sub/flake.lock").unwrap().as_deref(),
        Some("inside")
    );
    assert_eq!(read_in_tree(&tree, "../flake.lock").unwrap(), None);
    assert_eq!(read_in_tree(&tree, "flake.lock").unwrap(), None);
    assert_eq!(
        read_in_tree(&tmp.path().join("gone"), "flake.lock").unwrap(),
        None
    );
}
