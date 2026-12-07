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
