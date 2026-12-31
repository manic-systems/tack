# SPDX-License-Identifier: EUPL-1.2

let
  resolver = import ../../.tack;
  inputs = resolver { resolverDir = ./root; };
  replacement = toString inputs.replacement;
  original = toString ./original;
  level2 = toString ./level2;
in
assert
  !(builtins.tryEval (resolver {
    resolverDir = ./bad-global;
  })).success;
assert
  !(builtins.tryEval (resolver {
    resolverDir = ./bad-follow;
  })).success;
assert !(builtins.tryEval inputs.badlocal).success;
assert !(builtins.tryEval inputs.dupfollow).success;
assert !(builtins.tryEval inputs.badexclude).success;
# omitted tack pins point at resolvable lock nodes, so null can only come from
# the omit; a regression resolves them and fails the assert
assert inputs.top.mid.drop == null;
assert (builtins.tryEval inputs.top.mid.keepme).success;
assert (builtins.tryEval inputs.top.mid.scoped).success;
assert toString inputs.top.immediate == replacement;
assert toString inputs.top.mid.dep == replacement;
assert toString inputs.top.mid.immediate != replacement;
assert !(inputs.top ? __tack_policy);
assert inputs.top.policy.omitted == [ "drop" ];
assert inputs.topflake.policy.omitted == [ "drop" ];
# topflake's flake.lock maps `scoped` to a dead node: pure eval cannot fetch a
# real flake input offline, and tryEval cannot catch the dead-node abort, so
# this assert can only pass via the omit firing before node resolution
assert inputs.topflake.inputs.scoped == null;
assert (builtins.tryEval inputs.topflake.nested.scoped).success;
assert inputs.topflake.nested.drop == null;
assert toString inputs.topflake.nested.dep == replacement;
assert
  inputs._meta.replacement == {
    type = "path";
    path = "../replacement";
  };
assert
  inputs._meta.fixedpin == {
    type = "fixed";
    url = "https://example.invalid/fixed.txt";
    sha256 = "0000000000000000000000000000000000000000000000000000";
    unpack = "file";
  };
assert inputs._meta.ghpin.host == "github.com";
assert inputs._meta.ghpin.rev == "0123456789abcdef0123456789abcdef01234567";
assert inputs.top._meta.immediate == inputs._meta.replacement;
assert inputs.top._meta.mid.type == "path";
assert inputs.top.mid._meta.dep == inputs._meta.replacement;
assert !(inputs.top.mid._meta ? drop);
assert inputs.top.mid._meta ? keepme;
assert toString inputs.rechained == replacement;
assert
  inputs._meta.rechained == {
    type = "follows";
    follows = "replacement";
  };
assert !(builtins.tryEval inputs.loopa).success;
# lock-follows/flake.lock locks its nodes by this store path, and copying it
# first lets pure eval fetch them offline. child's `shared` follows
# `parent/dep`, so walking it through parent's outputs would recurse, and
# all_follow overrides that dep
assert builtins.seq (builtins.path {
  path = ./lock-follows/nodes;
  name = "source";
}) (toString inputs.lockflow.parent.child.shared == replacement);
# follows paths walk into tack pins of flake and fetch pins, as those pins'
# resolvers see them with the overrides they're given
assert toString inputs.viaflake == level2;
assert toString inputs.viaflakedeep == replacement;
assert toString inputs.viafetch == replacement;
assert toString inputs.viafetchdeep == replacement;
assert toString inputs.chained == replacement;
assert toString inputs.tablewalk.immediate == level2;
assert
  inputs._meta.chained == {
    type = "follows";
    follows = "topflake/mid/dep";
  };
# topflake has both a flake input and a tack pin named scoped; the flake
# input is omitted, so null can only come from it
assert toString inputs.bareclash == original;
assert toString inputs.tackclash == original;
assert inputs.flakeclash == null;
assert !(builtins.tryEval inputs.notack).success;
assert !(builtins.tryEval inputs.noflake).success;
# walking into a flake pin's tack pins doesn't evaluate its outputs
assert toString inputs.vialazy == original;
# an upstream resolver without __tack_nodes still offers its pins, but no deeper
assert toString inputs.vialegacy == original;
assert !(builtins.tryEval inputs.pastlegacy).success;
# reserved attrs stay under _patched, out of code filtering _meta and _patched
assert inputs._patched ? __tack_nodes;
assert !(inputs ? __tack_nodes);
# a bare walk that misses the tack pins never evaluates the resolver
assert inputs.throwbare == null;
assert !(builtins.tryEval inputs.throwtack).success;
# an upstream's lock-only all_follow target in array form is still its pin
assert toString inputs.viaauto == original;
# a placeholder flake input stands in for the pin, so a bare walk takes the pin
# (without the clash warning), and flake: still names the placeholder
assert toString inputs.viaplaceholder == original;
assert builtins.readFile inputs.placeholderinput == "";
# an all_follow rule's target that runs through inputs the rule rewires
# resolves as it is without the rule, and the rule applies everywhere
assert
  let
    guarded = resolver { resolverDir = ./guard-fetch; };
  in
  toString guarded.dep == original && toString guarded.other.dep == original;
assert toString (resolver { resolverDir = ./guard-flake; }).dep == original;
# however the path gets there: an upstream top-level follow, an upstream
# pin's own follows, or another rule; withdep's own dep is replacement
assert toString (resolver { resolverDir = ./guard-alias; }).dep == replacement;
assert toString (resolver { resolverDir = ./guard-table; }).dep == replacement;
assert
  let
    rewired = resolver { resolverDir = ./guard-rule; };
  in
  toString rewired.dep == replacement && toString rewired.top.mid.dep == replacement;
# two rules whose targets run through each other's inputs
assert
  let
    mutual = resolver { resolverDir = ./guard-mutual; };
  in
  toString mutual.dep == original && toString mutual.top.mid == level2;
# lock-follows locks dep to its nodes source
assert
  let
    nodes = builtins.path {
      path = ./lock-follows/nodes;
      name = "source";
    };
  in
  toString (resolver { resolverDir = ./guard-lock; }).dep == toString nodes;
# or a flake.lock follows, from b's dep to a's, off the path
assert
  let
    nodes = builtins.path {
      path = ./alias-lock/nodes;
      name = "source";
    };
  in
  toString (resolver { resolverDir = ./guard-lock-alias; }).dep == toString nodes;
# the variant a rule's target resolves in sees the flake inputs overriding
# pins too, so the rule walks the input in place of top, as dep itself does
assert
  let
    leaf = value: {
      inherit value;
      inputs = { };
      tackInputs = { };
    };
    top._patched.__tack_nodes.mid = leaf null // {
      tackInputs.dep = leaf ./replacement;
    };
    guarded = resolver {
      resolverDir = ./guard-fetch;
      flakeInputs = { inherit top; };
    };
  in
  toString guarded.dep == replacement && toString guarded.other.dep == replacement;
# a follows chain through a nesting cycle that never closes stops at the
# nesting cap rather than forwarding overrides forever
assert !(builtins.tryEval (toString (import ./endless-a/.tack).hosts.x)).success;
# one whose follows close stays well under it
assert toString (import ./nest-modules/.tack).hosts.modules.hosts.shared == original;
# pin follows that run through each other throw, naming the cycle, rather
# than overflowing the stack; a chain through the same pins that ends resolves
assert
  let
    cyclic = resolver { resolverDir = ./cycle-pins; };
  in
  !(builtins.tryEval (toString cyclic.p.immediate)).success
  && !(builtins.tryEval (toString cyclic.r.immediate)).success
  && toString cyclic.s.immediate == original;
# a flake.lock follows of [ ] (`follows = ""`) is the flake owning the lock;
# self-follows/flake.lock locks child by its nodes' store path
assert
  let
    selfref = builtins.seq (builtins.path {
      path = ./self-follows/nodes;
      name = "source";
    }) (resolver { resolverDir = ./self-lock; }).selfref;
  in
  toString selfref.child.up == toString ./self-follows && selfref.child.up.child ? up;
# a relative path in a flake.lock is a path in the flake holding it, or in
# the one its parent names, and may not leave that flake's source
assert
  let
    rel = (resolver { resolverDir = ./rel-lock; }).rel;
  in
  toString rel.sub == toString ./rel-flake/sub
  && toString rel.sub.leaf == toString ./rel-flake/sub/leaf
  && !(builtins.tryEval (toString rel.inputs.esc)).success;
# a flake.lock dir is a path in its node's source, and may not leave it
assert
  let
    escape = builtins.seq (builtins.path {
      path = ./self-follows/nodes;
      name = "source";
    }) (resolver { resolverDir = ./escape-lock; }).escape;
  in
  builtins.readFile "${escape.inside}/flake.nix"
  == builtins.readFile ./self-follows/nodes/child/flake.nix
  && !(builtins.tryEval (toString escape.esc)).success;
# a root pin locked as nix's `file` type is fetched as nix does; marker's url
# is original/marker's store path
assert
  let
    files =
      builtins.seq
        (builtins.path {
          path = ./original/marker;
          name = "marker";
        })
        (resolver {
          resolverDir = ./file-pin;
        });
  in
  builtins.readFile files.empty == ""
  && builtins.readFile files.marker == builtins.readFile ./original/marker
  &&
    files._meta.empty == {
      type = "file";
      url = "file:///dev/null";
      narHash = "sha256-d6xi4mKdjkX2JFicDIv5niSzpyI0m/Hnm8GGAIU04kY=";
    };
# a consumer's rules name an upstream's pins as its resolver does: a grouped
# pin by its own name, and never the group, which isn't a pin
assert toString (resolver { resolverDir = ./group-follows; }).up.dep == replacement;
assert
  let
    omitted = resolver { resolverDir = ./group-omit; };
  in
  omitted.up.dep == null
  && omitted.up.plain == null
  && !(omitted.up ? g)
  && !(omitted.bygroup ? g)
  && toString omitted.bygroup.dep == original;
# a follow onto an upstream's top-level follow replaces that name alone
assert
  let
    up = (resolver { resolverDir = ./alias-follows; }).up;
  in
  toString up.alias == replacement && toString up.real == toString ./withdep;
# an input other pins follow survives an omit on its own side, so the
# followers get it; followed-flake locks its inputs to lock-follows/nodes
assert
  let
    nodes = toString (
      builtins.path {
        path = ./lock-follows/nodes;
        name = "source";
      }
    );
    flakes = resolver { resolverDir = ./followed-omit; };
    scoped = resolver { resolverDir = ./followed-scoped; };
    tacks = resolver { resolverDir = ./followed-tack; };
  in
  toString flakes.p.x == nodes
  && toString flakes.q.x == nodes
  && scoped.p.inputs.x == null
  && toString tacks.up.plain == original
  && toString tacks.other.plain == original;
# a forced fetch_mode is forwarded to a recomposable fetch pin's resolver, as
# to a flake pin's; with nothing to forward it's still the path
assert
  (resolver {
    resolverDir = ./fetch-mode;
    fetch_mode = "build";
  }).up.policy.fetchMode == "build";
assert builtins.typeOf (resolver { resolverDir = ./fetch-mode; }).up == "path";
# a registry input, which only outputs names, is passed as nix passes it,
# and `inputs.self` is no input
assert
  let
    nodes = toString (
      builtins.path {
        path = ./lock-follows/nodes;
        name = "source";
      }
    );
    flakes = resolver { resolverDir = ./implicit-lock; };
  in
  toString flakes.implicit.x == nodes
  && builtins.attrNames flakes.implicit.inputs == [ "x" ]
  && builtins.attrNames flakes.selfinput.inputs == [ "x" ];
# config that does nothing warns, and evaluates as it did; the warnings are
# kept as data for these asserts
assert
  let
    noop = resolver { resolverDir = ./noop; };
    nodes = noop._patched.__tack_nodes;
  in
  toString noop.up.dep == replacement
  && toString noop.up.plain == original
  && builtins.length noop._patched.__tack_warnings == 1
  && builtins.length nodes.up.warnings == 3
  && builtins.length nodes.fx.warnings == 2;
true
