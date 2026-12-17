# SPDX-License-Identifier: EUPL-1.2

{
  # nix locks a relative path input relative to this flake
  inputs.sub.url = "path:./sub";
  inputs.esc = {
    url = "path:../escape";
    flake = false;
  };

  outputs = { sub, ... }: { inherit sub; };
}
