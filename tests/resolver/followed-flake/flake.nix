# SPDX-License-Identifier: EUPL-1.2

{
  # two plain inputs, locked to lock-follows/nodes' store path
  inputs.x = {
    flake = false;
  };
  inputs.y = {
    flake = false;
  };

  outputs = { x, y, ... }: { inherit x y; };
}
