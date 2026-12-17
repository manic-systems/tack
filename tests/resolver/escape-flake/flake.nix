# SPDX-License-Identifier: EUPL-1.2

{
  inputs.inside = {
    flake = false;
  };
  inputs.esc = {
    flake = false;
  };

  outputs = { inside, esc, ... }: { inherit inside esc; };
}
