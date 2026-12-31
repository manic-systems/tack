# SPDX-License-Identifier: EUPL-1.2

{
  inputs.a = { };
  inputs.b = { };

  outputs = { a, b, ... }: { inherit a b; };
}
