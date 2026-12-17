# SPDX-License-Identifier: EUPL-1.2

{
  inputs.dep = { };

  outputs = { dep, ... }: { inherit dep; };
}
