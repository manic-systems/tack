# SPDX-License-Identifier: EUPL-1.2

{
  # x comes from the registry: an outputs argument, not in inputs, which nix
  # locks all the same (here to lock-follows/nodes' store path)
  outputs = { self, x }: { inherit x; };
}
