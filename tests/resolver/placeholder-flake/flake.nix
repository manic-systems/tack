# SPDX-License-Identifier: EUPL-1.2

{
  # leaf is a placeholder for the tack pin of that name, as a recomposable
  # flake wires it for regular flake consumers
  inputs = {
    empty = {
      url = "file:///dev/null";
      flake = false;
    };
    leaf.follows = "empty";
  };

  outputs = _: throw "tack: placeholder-flake's outputs were forced";
}
