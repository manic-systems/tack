// SPDX-License-Identifier: EUPL-1.2

use super::declares_self_submodules;
use crate::commands::tests::nix_or_skip;

/// `inputs.self.submodules` read as nix reads it, however it's written
#[test]
fn self_submodules_are_read_as_nix_reads_them() {
    if !nix_or_skip() {
        return;
    }
    for (flake, wanted) in [
        ("{ inputs.self.submodules = true; outputs = _: { }; }", true),
        (
            "{ inputs = { self = { submodules = true; }; }; outputs = _: { }; }",
            true,
        ),
        (
            "let on = true; in { inputs.self.submodules = on; outputs = _: { }; }",
            true,
        ),
        (
            "{ inputs.self.submodules = false; outputs = _: { }; }",
            false,
        ),
        ("{ inputs.self.lfs = true; outputs = _: { }; }", false),
        (
            "{ inputs.a.url = \"github:o/r\"; outputs = { self, ... }: { submodules = 1; }; }",
            false,
        ),
        ("{ inputs.self.submodules = true; outputs = ", false),
    ] {
        assert_eq!(declares_self_submodules(flake), wanted, "{flake}");
    }
}
