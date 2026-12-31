# SPDX-License-Identifier: EUPL-1.2

{
  # `inputs.up.follows = ""` locks as `[ ]`, the flake that owns the lock
  inputs.up = { };

  outputs = { up, ... }: { inherit up; };
}
