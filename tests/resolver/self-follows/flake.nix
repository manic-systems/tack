# SPDX-License-Identifier: EUPL-1.2

{
  inputs.child = { };

  outputs = { child, ... }: { inherit child; };
}
