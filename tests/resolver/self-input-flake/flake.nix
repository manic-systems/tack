# SPDX-License-Identifier: EUPL-1.2

{
  # how nix fetches this flake itself (nix >= 2.27), which is no input
  inputs.self.submodules = true;
  inputs.x = {
    flake = false;
  };

  outputs = { self, x }: { inherit x; };
}
