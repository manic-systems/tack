# SPDX-License-Identifier: EUPL-1.2

{
  # and this one relative to sub, its parent
  inputs.leaf.url = "path:./leaf";

  outputs = { leaf, ... }: { inherit leaf; };
}
