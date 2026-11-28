# SPDX-License-Identifier: EUPL-1.2

# stands in for a resolver from before __tack_nodes
let
  resolved = import ../../../../.tack { resolverDir = ./.; };
in
resolved // { _patched = removeAttrs resolved._patched [ "__tack_nodes" ]; }
