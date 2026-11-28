# SPDX-License-Identifier: EUPL-1.2

# a follows path that only walks this flake's inputs must not evaluate it
throw "tack: throw-flake's resolver was evaluated"
