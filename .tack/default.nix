# SPDX-License-Identifier: EUPL-1.2
# tack-managed resolver. delete this line to take ownership; tack will leave it alone afterwards.
# tack-resolver: patched patchedDiff tag version signedBy groups archive defaultType nestedGroups topFollows public flakeInputs tackFollows fileType

let
  inherit (builtins)
    addErrorContext
    all
    attrNames
    attrValues
    compareVersions
    concatMap
    concatStringsSep
    any
    elem
    elemAt
    fetchGit
    filter
    foldl'
    fromJSON
    genList
    genericClosure
    hashFile
    head
    intersectAttrs
    isAttrs
    isList
    isString
    length
    listToAttrs
    mapAttrs
    match
    nixVersion
    path
    pathExists
    readFile
    readFileType
    removeAttrs
    replaceStrings
    split
    stringLength
    substring
    tail
    toFile
    trace
    tryEval
    warn
    ;

  validateInputNames =
    { value, location }:
    if !isList value || any (name: !isString name) value then
      throw "tack: ${location} must be an array of strings"
    else
      value;

  isPinGroup =
    entry:
    isAttrs entry
    && !(entry ? url)
    && all isAttrs (attrValues entry)
    && any (pin: pin ? url) (attrValues entry);

  flattenInputs =
    inputs:
    foldl' (
      acc: name:
      let
        entry = inputs.${name};
        pins =
          if isPinGroup entry then
            mapAttrs (
              pin: value:
              if value ? group then
                throw "tack: input '${pin}' sits under [inputs.${name}], so it can't also set group"
              else
                value // { group = name; }
            ) entry
          else
            { ${name} = entry; };
        clashes = filter (pin: acc ? ${pin}) (attrNames pins);
      in
      if clashes != [ ] then throw "tack: input '${head clashes}' is defined twice" else acc // pins
    ) { } (attrNames inputs);

  pinsOf =
    toml:
    mapAttrs (_: pin: if pin ? group then (toml.groups or { }).${pin.group} or { } // pin else pin) (
      flattenInputs (toml.inputs or { })
    );

  knownTypes = [
    "github"
    "gitlab"
    "git"
    "tarball"
    "file"
    "path"
    "indirect"
  ];

  # fetchTree's lastModifiedDate, YYYYMMDDHHMMSS in UTC
  formatEpoch =
    secs:
    let
      days = secs / 86400;
      daySecs = secs - days * 86400;
      shifted = days + 719468;
      era = shifted / 146097;
      dayOfEra = shifted - era * 146097;
      yearOfEra = (dayOfEra - dayOfEra / 1460 + dayOfEra / 36524 - dayOfEra / 146096) / 365;
      dayOfYear = dayOfEra - (365 * yearOfEra + yearOfEra / 4 - yearOfEra / 100);
      marchMonth = (5 * dayOfYear + 2) / 153;
      day = dayOfYear - (153 * marchMonth + 2) / 5 + 1;
      month = if marchMonth < 10 then marchMonth + 3 else marchMonth - 9;
      year = yearOfEra + era * 400 + (if month <= 2 then 1 else 0);
      pad = n: if n < 10 then "0${toString n}" else toString n;
    in
    "${toString year}${pad month}${pad day}${pad (daySecs / 3600)}${
      pad (daySecs / 60 - daySecs / 3600 * 60)
    }${pad (daySecs - daySecs / 60 * 60)}";

  fetchTreeAttrs = {
    type = null;
    owner = null;
    repo = null;
    host = null;
    url = null;
    id = null;
    ref = null;
    rev = null;
    narHash = null;
    lastModified = null;
    revCount = null;
    submodules = null;
    shallow = null;
    allRefs = null;
    name = null;
    lfs = null;
    exportIgnore = null;
    verifyCommit = null;
    keytype = null;
    publicKey = null;
    publicKeys = null;
    dirtyRev = null;
    dirtyShortRev = null;
    unpack = null;
    treeHash = null;
  };

  fetchGitAttrs = {
    url = null;
    ref = null;
    rev = null;
    narHash = null;
    submodules = null;
    shallow = null;
    allRefs = null;
    lfs = null;
    verifyCommit = null;
    keytype = null;
    publicKey = null;
    publicKeys = null;
  };

  # recursive NAR hash of an empty file (`file:///dev/null`), used for placeholder flake inputs
  emptyFileHash = "sha256-d6xi4mKdjkX2JFicDIv5niSzpyI0m/Hnm8GGAIU04kY=";

  # projects a consumer's follows may be forwarded through, see nestDepth
  maxNestDepth = 64;

  # fetchTarball ignores access-tokens, so prefer fetchTree when available, except
  # for the public pins tack update marks
  fetchLocked =
    {
      what,
      locked,
      public ? false,
    }:
    let
      type = locked.type or "";
      host = default: locked.host or default;
      verifyCommit = locked.verifyCommit or (locked ? publicKey || locked ? publicKeys);
      archiveUrl = {
        github = "https://${host "github.com"}/${locked.owner}/${locked.repo}/archive/${locked.rev}.tar.gz";
        gitlab = "https://${host "gitlab.com"}/api/v4/projects/${locked.owner}%2F${locked.repo}/repository/archive.tar.gz?sha=${locked.rev}";
        sourcehut = "https://${host "git.sr.ht"}/${locked.owner}/${locked.repo}/archive/${locked.rev}.tar.gz";
      };
      revInfo =
        if locked ? rev then
          {
            inherit (locked) rev;
            shortRev = substring 0 7 locked.rev;
          }
        else
          { };
      dateInfo =
        if locked ? lastModified then
          {
            inherit (locked) lastModified;
            lastModifiedDate = formatEpoch locked.lastModified;
          }
        else
          { };
      tarball = url: {
        outPath = fetchTarball {
          inherit url;
          sha256 = locked.narHash;
        };
        inherit (locked) narHash;
      };
    in
    if (locked.narHash or null) == emptyFileHash then
      {
        outPath = toFile "source" "";
        inherit (locked) narHash;
      }
    else if
      builtins ? fetchTree && !(public && archiveUrl ? ${type} && locked ? rev && locked ? narHash)
    then
      builtins.fetchTree locked
    else if !(locked ? narHash) then
      throw "tack: ${what} has no narHash and requires builtins.fetchTree"
    else if archiveUrl ? ${type} && locked ? rev then
      tarball archiveUrl.${type} // revInfo // dateInfo
    else if type == "tarball" then
      tarball locked.url // revInfo // dateInfo
    else if type == "git" && locked ? rev then
      dateInfo
      // {
        submodules = locked.submodules or false;
      }
      // removeAttrs (fetchGit (
        removeAttrs (intersectAttrs fetchGitAttrs locked) (
          (if locked.lfs or false then [ ] else [ "lfs" ])
          ++ (
            if verifyCommit then
              [ ]
            else
              [
                "verifyCommit"
                "keytype"
                "publicKey"
                "publicKeys"
              ]
          )
        )
        # nix 2.20 added exportIgnore and enabled it by default, and lix and older nix reject
        # it, lfs and verifyCommit outright. lix reports 2.18.3-lix
        // (
          if compareVersions nixVersion "2.20" >= 0 then
            { exportIgnore = locked.exportIgnore or false; }
          else
            { }
        )
        // (if locked.allRefs or false then { } else { shallow = locked.shallow or true; })
      )) [ "revCount" ]
      // (if locked ? revCount then { inherit (locked) revCount; } else { })
    else if type == "path" && substring 0 1 locked.path == "/" then
      {
        outPath = path {
          inherit (locked) path;
          sha256 = locked.narHash;
          name = "source";
        };
        inherit (locked) narHash;
        lastModified = locked.lastModified or 0;
        lastModifiedDate = formatEpoch (locked.lastModified or 0);
      }
    else
      throw "tack: ${what} has type '${type}', which requires builtins.fetchTree";

  call =
    {
      overrides ? { },
      # flake `outputs` args; non-placeholder inputs override same-named pins
      flakeInputs ? { },
      resolverDir ? ./.,
      pkgs ? null,
      system ? builtins.currentSystem or null,
      fetch_mode ? null,
      # internal: the [all_follow] rules a variant of this resolver drops, see
      # variants
      __without ? [ ],
    }:
    let
      pins = fromTOML (readFile (resolverDir + "/pins.toml"));
      lock = fromJSON (readFile (resolverDir + "/pins.lock.json"));
      declared =
        if
          any (reserved: pins.inputs or { } ? ${reserved}) [
            "_meta"
            "_patched"
            "_nested"
            "__tack_nodes"
          ]
        then
          throw "tack: '_meta', '_patched', '_nested' and '__tack_nodes' are reserved by tack, rename that input"
        else
          removeAttrs allPins (attrNames topFollowsRaw);
      allPins = pinsOf pins;
      topFollowsRaw = listToAttrs (
        concatMap (
          name:
          let
            pin = allPins.${name};
          in
          if !isString (pin.follows or null) then
            [ ]
          else if attrNames pin != [ "follows" ] then
            throw "tack: input '${name}' follows '${pin.follows}', so it can't set any other key or sit in a group"
          else
            [
              {
                inherit name;
                value = pin.follows;
              }
            ]
        ) (attrNames allPins)
      );
      flattenTarget =
        seen: target:
        let
          path = filter isString (split "/" target);
          first = head path;
        in
        if !isString target || !(topFollowsRaw ? ${first}) then
          target
        else if elem first seen then
          throw "tack: top-level follows loop through ${concatStringsSep " -> " (seen ++ [ first ])}"
        else
          flattenTarget (seen ++ [ first ]) (concatStringsSep "/" ([ topFollowsRaw.${first} ] ++ tail path));
      topFollows = mapAttrs (name: flattenTarget [ name ]) topFollowsRaw;
      all_follow_raw = pins.all_follow or { };
      # tackOverrides carries this reserved entry across nested resolver boundaries
      inheritedPolicy = overrides.__tack_policy or { };
      inheritedFollows = inheritedPolicy.follows or { };
      inheritedFollowMeta = inheritedPolicy.followMeta or { };
      inheritedOverrideMeta = inheritedPolicy.meta or { };
      inheritedOmitted = inheritedPolicy.omitted or [ ];
      inheritedOmitLayers = (inheritedPolicy.omit or { }).layers or [ ];
      # how many projects a consumer's policy came down through; a nesting
      # cycle whose follows never close would forward it forever
      nestDepth = inheritedPolicy.depth or 0;
      flakeCandidates = intersectAttrs allPins (
        removeAttrs flakeInputs [
          "self"
          "tackOverrides"
        ]
      );
      isPlaceholder = cand: cand == null || (cand.narHash or null) == emptyFileHash;
      pinOverrides = removeAttrs overrides [ "__tack_policy" ];
      forcedMode =
        let
          value = if fetch_mode != null then fetch_mode else inheritedPolicy.fetchMode or null;
        in
        if
          elem value [
            null
            "build"
            "eval"
          ]
        then
          value
        else
          throw "tack: fetch_mode must be 'build' or 'eval', got '${toString value}'";
      pinFetchMode =
        pin:
        if forcedMode != null then
          forcedMode
        else
          pin.fetch_mode or (pins.tack or { }).fetch_mode or "eval";

      all_omit_inputs =
        if !(pins ? omit_inputs) then
          [ ]
        else if !isAttrs pins.omit_inputs then
          throw "tack: omit_inputs must be a table with a names array"
        else
          validateInputNames {
            value = pins.omit_inputs.names or [ ];
            location = "omit_inputs.names";
          };

      checkFollowKeys =
        { follows, location }:
        let
          scopedName = key: match "(flake|tack):(.*)" key;
          clashes = filter (key: scopedName key != null && follows ? ${elemAt (scopedName key) 1}) (
            attrNames follows
          );
          clash = head clashes;
        in
        if clashes == [ ] then
          follows
        else
          throw "tack: ${location} has both '${elemAt (scopedName clash) 1}' and '${clash}', keep only one";

      # a variant drops some rules, but other pins still follow what they did
      allRules = warnAll ruleWarnings (normalizeRules all_follow_raw);
      ruleWarnings =
        map
          (
            key:
            "tack: all_follow.\"${key}\" = [ ... ] makes '${key}' a pin to follow, not a scoped rule; write the target unscoped and scope its aliases"
          )
          (
            filter (key: isList all_follow_raw.${key} && match "(flake|tack):.*" key != null) (
              attrNames all_follow_raw
            )
          );
      all_follow = removeAttrs allRules __without;

      # flatten `target = [aliases]` rows alongside `alias = "target"` rows
      normalizeRules =
        all_follow_raw:
        listToAttrs (
          concatMap (
            key:
            let
              val = all_follow_raw.${key};
            in
            if isList val then
              [
                {
                  name = key;
                  value = key;
                }
              ]
              ++ map (a: {
                name = a;
                value = key;
              }) val
            else if isString val then
              [
                {
                  name = key;
                  value = val;
                }
              ]
            else
              [ ]
          ) (attrNames all_follow_raw)
        );

      # path nodes are convenience pins, so return the live local path directly
      # because fetchTree rejects unlocked paths in pure eval
      fetchNode =
        {
          dir,
          name,
          node,
        }:
        let
          type = node.type or "";
        in
        if type == "path" then
          {
            outPath = if substring 0 1 node.path == "/" then node.path else dir + ("/" + node.path);
            lastModified = node.lastModified or 0;
          }
          // (if node ? narHash then { inherit (node) narHash; } else { })
        # a cold fetcher cache makes fetchTree re-unpack a locked tarball into the
        # git cache even when its store path exists, fetchTarball checks the store first
        else if type == "tarball" && node ? narHash && node ? lastModified then
          {
            outPath = fetchTarball {
              inherit (node) url;
              sha256 = node.narHash;
            };
            inherit (node) narHash lastModified;
            lastModifiedDate = formatEpoch node.lastModified;
          }
          // (
            if node ? rev then
              {
                inherit (node) rev;
                shortRev = substring 0 7 node.rev;
              }
            else
              { }
          )
        else if !(elem type knownTypes) then
          throw "tack: unknown lock type '${type}' for pin '${name}'"
        else
          # nix's fetchTree downloads a rev again even when tack update added it to
          # the store, fetchTarball finds it there
          fetchLocked {
            what = "pin '${name}'";
            locked = intersectAttrs fetchTreeAttrs node;
            public = node.public or false;
          };

      fetchPin =
        name:
        if !(lock ? ${name}) then
          throw "tack: pin '${name}' has no lock entry; run tack update"
        else
          fetchNode {
            dir = resolverDir;
            inherit name;
            node = lock.${name};
          };

      fetchFixed =
        { name, entry }:
        let
          # tack update adds the file to the store under this name, see fetch_fixed_pin
          raw = derivation {
            inherit name;
            inherit (entry) url;
            builder = "builtin:fetchurl";
            system = "builtin";
            outputHash = entry.sha256;
            outputHashAlgo = "sha256";
            outputHashMode = "flat";
          };
          unpacked = derivation {
            inherit name;
            builder = "builtin:unpack-channel";
            system = "builtin";
            src = raw;
            channelName = name;
          };
        in
        if (entry.unpack or "file") == "tarball" then unpacked.outPath + "/" + name else raw.outPath;

      # lix's builtin:fetchurl requires outputHashAlgo
      fetchArchive =
        node:
        let
          raw = derivation {
            name = "source-archive";
            url =
              {
                github = "https://codeload.github.com/${node.owner}/${node.repo}/tar.gz/${node.rev}";
                tarball = node.url;
              }
              .${node.type};
            builder = "builtin:fetchurl";
            system = "builtin";
            outputHash = node.archive.hash;
            outputHashAlgo = "sha256";
            outputHashMode = "flat";
            preferLocalBuild = true;
            impureEnvVars = [
              "http_proxy"
              "https_proxy"
              "ftp_proxy"
              "all_proxy"
              "no_proxy"
            ];
          };
          unpacked = derivation {
            name = "source";
            builder = "builtin:unpack-channel";
            system = "builtin";
            src = raw;
            channelName = "source";
            outputHash = node.archive.outHash;
            outputHashAlgo = "sha256";
            outputHashMode = "recursive";
            preferLocalBuild = true;
          };
        in
        unpacked.outPath + "/source";

      patchedTree =
        { name, pin }:
        let
          tree =
            lock.${name}.patched
              or (throw "tack: pin '${name}' has patches but no patched tree, run tack update ${name}");
          vendored =
            digest:
            let
              file = resolverDir + "/${digest.file}";
            in
            if pathExists file then
              file
            else
              throw "tack: patch ${digest.file} for pin '${name}' is missing, if this is a flake make sure it is tracked by git (git add .tack/patches)";
          current =
            map (digest: digest.source) tree.patches == pin.patches
            && all (digest: hashFile "sha256" (vendored digest) == digest.sha256) tree.patches;
        in
        if current then
          tree
        else
          throw "tack: patches for '${name}' changed since the lock was written, run tack update ${name}";

      # tack builds patched trees and adds them to the store, so eval only
      # fetches a locked path and never builds
      fetchPatched =
        { name, pin }:
        let
          node = lock.${name} or { };
          tree = patchedTree { inherit name pin; };
          fetched =
            addErrorContext
              "tack: the patched tree of '${name}' is not in the store, run tack materialize or nix-build .tack -A _patched -o .tack/patched, or tack update ${name} if the lock was edited by hand"
              (fetchLocked {
                what = "the patched tree of '${name}'";
                locked = {
                  type = "path";
                  inherit (tree) path narHash;
                }
                // (if tree ? lastModified then { inherit (tree) lastModified; } else { });
              });
        in
        fetched
        // (
          if node ? rev then
            {
              dirtyRev = node.rev + "-dirty";
              dirtyShortRev = substring 0 7 node.rev + "-dirty";
            }
          else
            { }
        );

      patchTools =
        if pkgs != null then
          pkgs
        else if !(lock ? nixpkgs) then
          throw "tack: building patched trees needs a nixpkgs pin, or pass one with nix-build .tack -A _patched --arg pkgs 'import <nixpkgs> {}'"
        else if system == null then
          throw "tack: building patched trees needs a system argument in pure eval"
        else
          import (fetchPin "nixpkgs") {
            inherit system;
            config = { };
            overlays = [ ];
          };

      ownPatched = listToAttrs (
        map (name: {
          inherit name;
          value = buildPatched {
            inherit name;
            pin = declared.${name};
          };
        }) (filter (name: (declared.${name}.patches or [ ]) != [ ]) (attrNames declared))
      );

      # pinned projects are read as data, never imported, since their resolvers
      # are upstream code
      plainName = name: isString name && match "[A-Za-z0-9_+-][A-Za-z0-9._+-]*" name != null;
      plainDir =
        dir:
        isString dir
        && match "[A-Za-z0-9_+-][A-Za-z0-9._+-]*(/[A-Za-z0-9_+-][A-Za-z0-9._+-]*)*" dir != null;
      sriHash = hash: isString hash && match "sha256-[A-Za-z0-9+/]{43}=" hash != null;
      fetchedNode =
        node:
        isAttrs node
        && sriHash (node.narHash or null)
        && elem (node.type or "") [
          "github"
          "gitlab"
          "git"
          "tarball"
        ];
      # readFileType throws below a symlink
      isType =
        type: root: relative:
        (foldl'
          (
            parent: part:
            let
              path = parent.path + "/${part}";
            in
            {
              inherit path;
              type = if parent.type == "directory" && pathExists path then readFileType path else null;
            }
          )
          {
            path = root;
            type = "directory";
          }
          (filter (part: isString part && part != "") (split "/" relative))
        ).type == type;

      tackProjectAt =
        root:
        let
          dir = root + "/.tack";
          pinsFile = fromTOML (readFile (dir + "/pins.toml"));
          lockFile = fromJSON (readFile (dir + "/pins.lock.json"));
          inputs = if isAttrs (pinsFile.inputs or null) then pinsOf pinsFile else { };
        in
        if !isType "regular" root ".tack/pins.toml" || !isType "regular" root ".tack/pins.lock.json" then
          null
        else
          {
            inherit dir inputs;
            lock = if isAttrs lockFile then intersectAttrs inputs lockFile else { };
          };

      lockedPatch =
        project: name:
        let
          node = project.lock.${name};
          tree = node.patched;
          diff = project.dir + "/diffs/${name}.diff";
        in
        if !plainName name || !isAttrs (node.patched or null) then
          { skip = null; }
        else if !fetchedNode node || !sriHash (tree.narHash or null) then
          { skip = "its lock entry isn't a locked fetch"; }
        else if !isString (tree.diff or null) then
          { skip = "its lock predates generated diffs"; }
        else if
          !isType "regular" project.dir "diffs/${name}.diff" || hashFile "sha256" diff != tree.diff
        then
          { skip = "diffs/${name}.diff is missing or doesn't match its lock"; }
        else
          {
            inherit diff;
            inherit (tree) narHash;
            drv = patchDerivation {
              upstream = fetchNode {
                inherit (project) dir;
                inherit name node;
              };
              inherit diff;
              inherit (tree) narHash;
            };
          };

      pinnedProjects =
        project:
        concatMap (
          name:
          let
            pin = project.inputs.${name};
            node = project.lock.${name} or null;
            subdir = if pin ? dir then "/" + pin.dir else "";
            patch = lockedPatch project name;
            tackHeader = "\ndiff --git \"?a/${
              replaceStrings [ "." "+" ] [ "\\." "\\+" ] (if pin ? dir then pin.dir + "/" else "")
            }\\.tack/";
            patchesTack = patch ? drv && length (split tackHeader ("\n" + readFile patch.diff)) > 1;
            source =
              (fetchNode {
                inherit (project) dir;
                inherit name node;
              }).outPath;
            root = source + subdir;
          in
          if
            !plainName name
            || !isAttrs pin
            || (pin.type or "") == "fixed"
            || pin ? dir && !plainDir pin.dir
            || !fetchedNode node
          then
            [ ]
          else
            [
              {
                key = node.narHash + subdir + (if patchesTack then "#patched" else "");
                project =
                  if patchesTack then
                    trace "tack: not following the pins of '${name}' in ${toString project.dir}, its patch rewrites its .tack" null
                  else if isType "directory" source subdir then
                    tackProjectAt root
                  else
                    null;
              }
            ]
        ) (attrNames project.inputs);

      nestedProjects = genericClosure {
        startSet = pinnedProjects {
          dir = resolverDir;
          inputs = declared;
          inherit lock;
        };
        operator = item: if item.project == null then [ ] else pinnedProjects item.project;
      };

      nestedPatched = listToAttrs (
        concatMap (
          item:
          let
            inherit (item) project;
            build =
              name:
              let
                patch = lockedPatch project name;
              in
              if patch ? drv then
                [
                  {
                    name = "${name}-${replaceStrings [ "/" ] [ "_" ] (substring 7 12 patch.narHash)}";
                    value = patch.drv;
                  }
                ]
              else if patch.skip == null then
                [ ]
              else
                trace "tack: skipping patched pin '${name}' of ${toString project.dir}, ${patch.skip}" [ ];
          in
          if project == null then [ ] else concatMap build (attrNames project.lock)
        ) nestedProjects
      );

      buildPatched =
        { name, pin }:
        let
          tree = patchedTree { inherit name pin; };
          diff = resolverDir + "/diffs/${name}.diff";
        in
        patchDerivation {
          upstream = fetchPin name;
          diff =
            if !(tree ? diff) then
              throw "tack: the lock has no generated diff for '${name}', run tack update ${name}"
            else if !pathExists diff then
              throw "tack: diffs/${name}.diff is missing, if this is a flake make sure it is tracked by git (git add .tack/diffs)"
            else if hashFile "sha256" diff != tree.diff then
              throw "tack: diffs/${name}.diff doesn't match the lock, run tack update ${name}"
            else
              diff;
          inherit (tree) narHash;
        };

      # same name and hash as tack's tree, so the same store path
      patchDerivation =
        {
          upstream,
          diff,
          narHash,
        }:
        derivation {
          name = "source";
          inherit (patchTools.stdenv.buildPlatform) system;
          builder = "${patchTools.bash}/bin/bash";
          args = [
            "-euc"
            ''
              cp -R "$upstream" "$out"
              chmod -R u+w "$out"
              cd "$out"
              if [ -s "$diff" ]; then git apply "$diff"; fi
            ''
          ];
          PATH = concatStringsSep ":" (
            map (tool: "${tool}/bin") [
              patchTools.coreutils
              patchTools.gitMinimal
            ]
          );
          HOME = "/homeless-shelter";
          upstream = upstream.outPath;
          inherit diff;
          outputHash = narHash;
          outputHashMode = "recursive";
          outputHashAlgo = "sha256";
        };

      metaFields = {
        github = [
          "owner"
          "repo"
          "host"
          "tag"
          "version"
          "rev"
          "narHash"
          "lastModified"
        ];
        gitlab = [
          "owner"
          "repo"
          "host"
          "tag"
          "version"
          "rev"
          "narHash"
          "lastModified"
        ];
        git = [
          "url"
          "ref"
          "tag"
          "version"
          "rev"
          "narHash"
          "lastModified"
        ];
        tarball = [
          "url"
          "rev"
          "narHash"
          "lastModified"
        ];
        indirect = [ "id" ];
        file = [
          "url"
          "narHash"
        ];
        path = [
          "path"
          "narHash"
          "lastModified"
        ];
        fixed = [
          "url"
          "tag"
          "version"
          "sha256"
          "unpack"
        ];
      };
      metaDefaults = {
        github.host = "github.com";
        gitlab.host = "gitlab.com";
        fixed.unpack = "file";
      };
      lockedFields = {
        rev = null;
        narHash = null;
        lastModified = null;
      };

      # indirect entries lock only an id, so their revision comes from the registry fetch
      pinMeta =
        name:
        let
          entry = lock.${name} or (throw "tack: pin '${name}' has no lock entry; run tack update");
          type = entry.type or "unknown";
          fields = listToAttrs (
            map (field: {
              name = field;
              value = null;
            }) (metaFields.${type} or [ ])
          );
          fetched = if type == "indirect" then intersectAttrs lockedFields (fetchPin name) else { };
        in
        (metaDefaults.${type} or { })
        // intersectAttrs fields entry
        // fetched
        // intersectAttrs { group = null; } (declared.${name} or { })
        // {
          inherit type;
        };

      resolveFollowMeta = mapAttrs (_: target: selfMeta.${target} or { type = "upstream"; });

      resolveSpec =
        { upLock, spec }:
        if isList spec then
          walkPath {
            inherit upLock;
            nodeName = upLock.root;
            path = spec;
          }
        else
          spec;

      walkPath =
        {
          upLock,
          nodeName,
          path,
        }:
        if path == [ ] then
          nodeName
        else if !(upLock.nodes ? ${nodeName}) then
          throw "tack: follows path dead-end: no node '${nodeName}' in flake.lock"
        else
          let
            key = head path;
            inputs = upLock.nodes.${nodeName}.inputs or { };
          in
          if !(inputs ? ${key}) then
            throw "tack: follows path dead-end: node '${nodeName}' has no input '${key}'"
          else
            walkPath {
              inherit upLock;
              nodeName = resolveSpec {
                inherit upLock;
                spec = inputs.${key};
              };
              path = tail path;
            };

      # a global rule's target, through top-level follows
      ruleTarget = key: flattenTarget [ ] all_follow.${key};

      # a rule onto a path resolves it in a variant of this resolver without
      # the rules onto that target. the walk may run through inputs those
      # rules rewire, however it gets there (a flake.lock or top-level follow,
      # a pin's follows, another rule), and would loop back to the target. a
      # variant reads the same pins, and evaluates only what the walk reaches
      variants = listToAttrs (
        map (target: {
          name = target;
          value = call {
            inherit
              overrides
              flakeInputs
              resolverDir
              pkgs
              system
              fetch_mode
              ;
            __without = __without ++ filter (key: ruleTarget key == target) (attrNames all_follow);
          };
        }) (filter (target: match ".*/.*" target != null) (map ruleTarget (attrNames all_follow)))
      );

      # the node a global rule follows, which every input it rewires shares
      ruleNode =
        key:
        let
          target = ruleTarget key;
        in
        if variants ? ${target} then
          walkTarget variants.${target}._patched.__tack_nodes target
        else
          walkTarget nodes all_follow.${key};

      # a pin's own follows, but those onto its own input of that name, which
      # do nothing
      sameEdgeOf =
        { name, pin }:
        let
          local = pin.follows or { };
        in
        filter (
          k:
          let
            m = match "(flake|tack):(.*)" k;
          in
          flattenTarget [ ] local.${k} == "${name}/${if m == null then k else elemAt m 1}"
        ) (if isAttrs local then attrNames local else [ ]);
      levelFollowsOf =
        { name, pin }:
        let
          local = pin.follows or { };
        in
        if isAttrs local then
          removeAttrs local (sameEdgeOf {
            inherit name pin;
          })
        else
          local;

      # warnings for config that does nothing. a variant reads the same
      # config, so only this resolver's own call warns
      warnAll =
        messages: value:
        if __without != [ ] then value else foldl' (value: message: warn message value) value messages;

      # the pin follows that a follow onto `pin/key/...` walks next: the key's
      # own follows on that pin's level, unless a consumer's overrides it
      nextFollow =
        target:
        let
          path = filter isString (split "/" (flattenTarget [ ] target));
          pin = head path;
          step = elemAt path 1;
          m = match "(flake|tack):(.*)" step;
          bare = if m == null then step else elemAt m 1;
          follows = levelFollowsOf {
            name = pin;
            pin = declared.${pin};
          };
          # a bare step may take either side, so only a bare key surely
          # rewires it
          keys = filter (key: isAttrs follows && follows ? ${key}) (
            [ bare ] ++ (if m == null then [ ] else [ step ])
          );
        in
        if
          !isString target
          || length path < 2
          || !(declared ? ${pin})
          || keys == [ ]
          || inheritedFollows ? "flake:${bare}"
          || inheritedFollows ? "tack:${bare}"
        then
          null
        else
          {
            inherit pin;
            key = head keys;
            target = follows.${head keys};
          };

      # pin follows are static strings, so one running back into itself
      # through other pins' follows (`P.x = "Q/y"`, `Q.y = "P/x"`) is found
      # here rather than recursing until the stack overflows
      followCycle =
        seen: target:
        let
          next = nextFollow target;
          label = "${next.pin}/${next.key}";
        in
        if next == null then
          null
        else if elem label seen then
          seen ++ [ label ]
        else
          followCycle (seen ++ [ label ]) next.target;

      checkedFollow =
        {
          name,
          key,
          target,
        }:
        let
          cycle = followCycle [ "${name}/${key}" ] target;
        in
        if cycle == null then
          target
        else
          throw "tack: inputs.${name}.follows.${key} never resolves, its follows run into a cycle: ${concatStringsSep " -> " cycle}";

      followsFor =
        { name, pin }:
        let
          prefix = name + "/";
          # a rule onto this pin itself would make its own inputs follow it
          selfTargeted = filter (k: ruleTarget k == name) (attrNames all_follow);
          intoSelf = filter (
            k: substring 0 (stringLength prefix) (flattenTarget [ ] allRules.${k}) == prefix
          ) (attrNames allRules);
          followedOn =
            side:
            concatMap (
              key:
              let
                m = match "(flake|tack):(.*)" key;
              in
              if m == null then
                [ key ]
              else if head m == side then
                [ (elemAt m 1) ]
              else
                [ ]
            ) intoSelf;
          local = levelFollowsOf { inherit name pin; };
        in
        {
          level = {
            global = removeAttrs all_follow selfTargeted;
            # other pins follow these, so an omit must not throw them away;
            # a scoped rule only follows its own side
            selfFollowed = {
              flake = followedOn "flake";
              tack = followedOn "tack";
            };
            local =
              if isAttrs local then
                mapAttrs (
                  key: target:
                  checkedFollow {
                    inherit name key target;
                  }
                ) local
              else
                local;
            localLocation = "inputs.${name}.follows";
            excluded = pin.exclude_follow or [ ];
            inherited = inheritedFollows;
            inheritedMeta = inheritedFollowMeta;
          };
          deep = {
            global = all_follow;
            local = { };
            localLocation = "inputs.${name}.follows";
            excluded = pin.exclude_follow or [ ];
            inherited = inheritedFollows;
            inheritedMeta = inheritedFollowMeta;
          };
        };

      matchesInput =
        {
          rules,
          side,
          name,
        }:
        any (rule: rule == "*" || rule == name || rule == "${side}:*" || rule == "${side}:${name}") rules;

      omitsFor =
        { name, pin }:
        let
          localOmitted = validateInputNames {
            value = pin.omit_inputs or [ ];
            location = "inputs.${name}.omit_inputs";
          };
          localKept = validateInputNames {
            value = pin.keep_inputs or [ ];
            location = "inputs.${name}.keep_inputs";
          };
        in
        builtins.deepSeq localOmitted (
          builtins.deepSeq localKept {
            layers = inheritedOmitLayers ++ [
              {
                omitted = all_omit_inputs ++ localOmitted;
                kept = localKept;
              }
            ];
          }
        );

      # layers run outermost first and a keep only cancels omits from its own
      # layer or deeper, so a nested project cannot undo its consumer's omit
      shouldOmit =
        {
          omit,
          side,
          name,
        }:
        let
          go =
            layers:
            layers != [ ]
            && !(matchesInput {
              rules = (head layers).kept;
              inherit side name;
            })
            && (
              matchesInput {
                rules = (head layers).omitted;
                inherit side name;
              }
              || go (tail layers)
            );
        in
        go omit.layers;

      omittedInput =
        { side, name }:
        warn "tack: ${side} input '${name}' was omitted by omit_inputs, ${name} will be null" null;

      # follows paths walk these nodes rather than flake results, since reading a
      # result's `inputs` forces its outputs, which may depend on the follower
      inputNode = value: {
        inherit value;
        inputs = mapAttrs (_: inputNode) (value.inputs or { });
        tackInputs = if isAttrs value then (value._patched or { }).__tack_nodes or { } else { };
      };

      # an upstream's resolver, with its overrides when they're forwarded
      # (lazy: only forced when an actual follows pin requires it)
      upstreamResolver =
        {
          dir,
          tackCall,
          forward,
        }:
        let
          resolver = import (dir + "/.tack");
        in
        if forward && resolver ? __functor then resolver { inherit (tackCall) overrides; } else resolver;

      # an upstream's tack pins for follows walks, named from its pins.toml
      # and lock alone so a walk missing them doesn't evaluate its resolver
      tackNodesOf =
        {
          dir,
          tackCall,
          upstream,
        }:
        let
          lockPath = dir + "/.tack/pins.lock.json";
          upLock = if pathExists lockPath then fromJSON (readFile lockPath) else { };
          autoTargets = attrValues (normalizeRules (tackCall.upPins.all_follow or { }));
          names = attrNames (pinsOf tackCall.upPins) ++ filter (n: elem n autoTargets) (attrNames upLock);
          own = (upstream._patched or { }).__tack_nodes or null;
          # a resolver predating __tack_nodes only offers its pins' values
          node =
            name:
            if own == null then
              {
                value = upstream.${name};
                inputs = { };
                tackInputs = { };
                opaque = "the resolver in ${toString dir}/.tack predates follows paths into its pins' inputs";
              }
            else
              own.${name}
                or (throw "tack: ${toString dir}/.tack declares '${name}', but its resolver has no such pin");
        in
        if !(tackCall.hasTack && pathExists (dir + "/.tack/default.nix")) then
          { }
        else
          listToAttrs (
            map (name: {
              inherit name;
              value = node name;
            }) names
          );

      # past the pin, a segment is `tack:name` for the upstream's tack pin,
      # `flake:name` for its flake input, or a bare name, which takes the tack
      # pin when the upstream has both
      followStep =
        target: node: key:
        let
          m = match "(flake|tack):(.*)" key;
          name = if m == null then key else elemAt m 1;
          missing = what: throw "tack: follows target '${target}' has no ${what} '${name}'";
        in
        if node ? opaque then
          throw "tack: follows target '${target}' can't walk into '${key}', ${node.opaque}"
        else if m == null then
          if !(node.tackInputs ? ${name}) then
            node.inputs.${name} or (missing "tack pin or flake input")
          else if node.inputs ? ${name} && !(elem name (node.placeholders or [ ])) then
            warn
              "tack: follows target '${target}' takes the tack pin '${name}' over the flake input of that name; write tack:${name} or flake:${name} to pick one"
              node.tackInputs.${name}
          else
            node.tackInputs.${name}
        else if head m == "tack" then
          node.tackInputs.${name} or (missing "tack pin")
        else
          node.inputs.${name} or (missing "flake input");

      # `pin/input/...` walks the inputs and tack pins that pin was evaluated
      # with, as a flake.nix follows walks flake inputs
      walkTarget =
        pins: target:
        let
          path = filter isString (split "/" target);
          name = head path;
          pin =
            pins.${name} or (
              if
                any (alias: all_follow.${alias} == name && substring 0 5 alias != "tack:") (attrNames all_follow)
              then
                throw "tack: all_follow target '${name}' has no lock entry; run tack update"
              else
                throw "tack: follows target '${name}' is not a pin"
            );
        in
        foldl' (followStep target) pin (tail path);
      resolveFollows = mapAttrs (_: walkTarget nodes);

      # follow keys are `flake:name`, `tack:name`, or bare `name`
      # project onto one side, rekeyed to bare names; exclusions apply only
      # to global follows, before level-local follows are merged over them
      projectFollows =
        {
          side,
          follows,
          location,
          excluded ? [ ],
        }:
        let
          checked = checkFollowKeys { inherit follows location; };
        in
        listToAttrs (
          concatMap (
            key:
            let
              m = match "(flake|tack):(.*)" key;
            in
            if
              m == null
              && !(matchesInput {
                rules = excluded;
                inherit side;
                name = key;
              })
            then
              [
                {
                  name = key;
                  value = follows.${key};
                }
              ]
            else if
              m != null
              && head m == side
              && !(matchesInput {
                rules = excluded;
                inherit side;
                name = elemAt m 1;
              })
            then
              [
                {
                  name = elemAt m 1;
                  value = follows.${key};
                }
              ]
            else
              [ ]
          ) (attrNames checked)
        );

      followLayersForSide =
        {
          side,
          policy,
          resolve,
          resolveGlobal,
          inherited,
        }:
        resolveGlobal (projectFollows {
          inherit side;
          follows = policy.global;
          location = "all_follow";
          excluded = policy.excluded;
        })
        // resolve (projectFollows {
          inherit side;
          follows = policy.local;
          location = policy.localLocation;
        })
        // projectFollows {
          inherit side;
          follows = inherited;
          location = "inherited follows";
        };

      followNodesForSide =
        { side, policy }:
        followLayersForSide {
          inherit side policy;
          resolve = resolveFollows;
          # global rules are this resolver's own, by their scoped or bare key
          resolveGlobal = mapAttrs (
            name: _: ruleNode (if all_follow ? "${side}:${name}" then "${side}:${name}" else name)
          );
          inherited = mapAttrs (_: inputNode) policy.inherited;
        };

      followOverridesForSide = args: mapAttrs (_: node: node.value) (followNodesForSide args);

      followMetaForSide =
        { side, policy }:
        followLayersForSide {
          inherit side policy;
          resolve = resolveFollowMeta;
          resolveGlobal = resolveFollowMeta;
          inherited = policy.inheritedMeta;
        };

      scopedFollowValues =
        side: values:
        listToAttrs (
          map (name: {
            name = "${side}:${name}";
            value = values.${name};
          }) (attrNames values)
        );

      propagatedPolicy =
        {
          omit,
          follows,
          omitted,
          meta,
        }:
        let
          followValues =
            scopedFollowValues "flake" (followOverridesForSide {
              side = "flake";
              policy = follows;
            })
            // scopedFollowValues "tack" (followOverridesForSide {
              side = "tack";
              policy = follows;
            });
          active = any (layer: layer.omitted != [ ] || layer.kept != [ ]) omit.layers || followValues != { };
        in
        {
          inherit active;
          override = {
            __tack_policy = {
              inherit omit omitted meta;
              depth = nestDepth + 1;
              fetchMode = forcedMode;
              follows = followValues;
              followMeta = scopedFollowValues "tack" (followMetaForSide {
                side = "tack";
                policy = follows;
              });
            };
          };
        };

      omitOverridesFor =
        {
          side,
          inputs,
          omit,
        }:
        listToAttrs (
          map (name: {
            inherit name;
            value = omittedInput { inherit side name; };
          }) (filter (name: shouldOmit { inherit omit side name; }) (attrNames inputs))
        );

      tackCallFor =
        {
          dir,
          omit,
          levelFollows,
          deepFollows,
          # the flake inputs beside its tack pins, if it's a flake
          flakeNames ? { },
        }:
        let
          tackPinsPath = dir + "/.tack/pins.toml";
          hasTack = pathExists tackPinsPath;
          upPins = if hasTack then fromTOML (readFile tackPinsPath) else { };
          # its pins by the names its resolver gives them, grouped ones
          # included and group names not, as long as its resolver can read
          # them
          flatPins = tryEval (if isAttrs (upPins.inputs or null) then pinsOf upPins else { });
          tackInputs = if flatPins.success then flatPins.value else upPins.inputs or { };
          # a follow onto an upstream's top-level follow replaces that name
          # alone, not the pin it follows
          aliased = filter (name: isString (tackInputs.${name}.follows or null)) (attrNames tackOverrides);
          tackOverrides = intersectAttrs tackInputs (followOverridesForSide {
            side = "tack";
            policy = levelFollows;
          });
          tackOmitOverrides = omitOverridesFor {
            side = "tack";
            inputs = removeAttrs tackInputs ((levelFollows.selfFollowed or { }).tack or [ ]);
            inherit omit;
          };
          effectiveTackOverrides = tackOmitOverrides // tackOverrides;
          propagated = propagatedPolicy {
            inherit omit;
            follows = deepFollows;
            omitted = attrNames (removeAttrs tackOmitOverrides (attrNames tackOverrides));
            meta = intersectAttrs tackInputs (followMetaForSide {
              side = "tack";
              policy = levelFollows;
            });
          };
          supportsOverrides = (upPins.tack or { }).recomposable or false;
          direct = effectiveTackOverrides != { };
          needed = direct || propagated.active;
          # policy for deeper levels may match nothing below, so only a direct override warns
          blocked = hasTack && direct && !supportsOverrides;
          # a pin's own follows apply to its own inputs alone
          local = if isAttrs (levelFollows.local or null) then levelFollows.local else { };
          matches =
            key:
            let
              m = match "(flake|tack):(.*)" key;
              name = if m == null then key else elemAt m 1;
            in
            if m == null then
              flakeNames ? ${name} || tackInputs ? ${name}
            else if head m == "flake" then
              flakeNames ? ${name}
            else
              tackInputs ? ${name};
          unmatched = filter (key: !matches key) (attrNames local);
          warnings =
            map (
              name:
              "tack: ${toString dir}: '${name}' is a top-level follow of '${tackInputs.${name}.follows}' there, so following it replaces '${name}' alone; follow '${tackInputs.${name}.follows}' to rewire both"
            ) aliased
            ++ map (
              key:
              let
                m = match "(flake|tack):(.*)" key;
                what =
                  if m == null then
                    "flake input or tack pin '${key}'"
                  else if head m == "flake" then
                    "flake input '${elemAt m 1}'"
                  else
                    "tack pin '${elemAt m 1}'";
              in
              "tack: ${levelFollows.localLocation}.${key} does nothing, ${toString dir} has no ${what}"
            ) unmatched;
        in
        {
          inherit
            hasTack
            upPins
            supportsOverrides
            direct
            needed
            warnings
            ;
          overrides = effectiveTackOverrides // propagated.override;
          report =
            value:
            warnAll warnings (
              if blocked then
                trace "tack: ${toString dir}: not marked recomposable (set [tack] recomposable = true); overrides will not reach upstream" value
              else
                value
            );
        };

      # the parts of a path inside a tree, or null where `..` leaves it
      treePath =
        path:
        foldl' (
          parts: part:
          if parts == null || part == "" || part == "." then
            parts
          else if part != ".." then
            parts ++ [ part ]
          else if parts == [ ] then
            null
          else
            genList (elemAt parts) (length parts - 1)
        ) [ ] (filter isString (split "/" path));

      # where a flake.lock node sits: its source, and the dir in it. a
      # relative `path` node is a path in the flake its `parent` names (the
      # flake owning the lock by default), as nix has it, and isn't fetched
      lockSource =
        {
          upLock,
          ownerSource,
          nodeName,
        }:
        let
          node = upLock.nodes.${nodeName};
          inherit (node) locked;
          what = "flake.lock node '${nodeName}'";
          relative = (locked.type or "") == "path" && substring 0 1 locked.path != "/";
          parentName = resolveSpec {
            inherit upLock;
            spec = node.parent or [ ];
          };
          parent =
            if parentName == upLock.root then
              ownerSource
            else
              lockSource {
                inherit upLock ownerSource;
                nodeName = parentName;
              };
          inside = treePath "${parent.subdir}/${locked.path}/${locked.dir or ""}";
        in
        # a lock from upstream could otherwise read any local file
        if treePath (locked.dir or "") == null then
          throw "tack: ${what} has dir '${locked.dir}', which leaves its source"
        else if !relative then
          {
            sourceInfo = fetchLocked {
              inherit what;
              locked = removeAttrs locked [ "dir" ];
            };
            subdir = locked.dir or "";
          }
        else if inside == null then
          throw "tack: ${what} has path '${locked.path}', which leaves the source of the flake holding it"
        else
          {
            inherit (parent) sourceInfo;
            subdir = concatStringsSep "/" inside;
          };

      mkCallerNodes =
        {
          upLock,
          nodeName,
          rawInputs,
          levelOverrides,
          selfFollowed,
          rootInputs,
          lockOwner,
          ownerSource,
          deepFollows,
          omit,
        }:
        mapAttrs (
          n: _decl:
          levelOverrides.${n} or (
            if
              !(elem n selfFollowed)
              && shouldOmit {
                inherit omit;
                side = "flake";
                name = n;
              }
            then
              inputNode (omittedInput {
                side = "flake";
                name = n;
              })
            else if upLock != null then
              let
                ref =
                  (upLock.nodes.${nodeName}.inputs or { }).${n}
                    or (throw "tack: input '${n}' declared but not in flake.lock node '${nodeName}'");
                # a lock follows path names the root's input, which may itself be followed or omitted
                followed = foldl' (
                  node: key:
                  node.inputs.${key} or (throw "tack: follows path dead-end: no input '${key}' along ${toString ref}")
                ) rootInputs.${head ref} (tail ref);
                childName = resolveSpec {
                  inherit upLock;
                  spec = ref;
                };
                childNode = upLock.nodes.${childName};
                child = lockSource {
                  inherit upLock ownerSource;
                  nodeName = childName;
                };
                childSrc = child.sourceInfo;
              in
              # `follows = ""` locks as [ ], the flake owning the lock
              if ref == [ ] then
                lockOwner
              else if isList ref then
                followed
              else if childNode.flake or true then
                evalTransitive {
                  inherit
                    upLock
                    rootInputs
                    lockOwner
                    ownerSource
                    omit
                    ;
                  nodeName = childName;
                  sourceInfo = childSrc;
                  dir = if child.subdir == "" then null else child.subdir;
                  follows = deepFollows;
                }
              else if child.subdir != "" then
                inputNode (
                  childSrc
                  // {
                    outPath = childSrc.outPath + "/" + child.subdir;
                    sourceInfo = childSrc;
                  }
                )
              else
                inputNode childSrc
            else
              throw "tack: no flake.lock; cannot resolve input '${n}'"
          )
        ) rawInputs;

      mkFlakeResult =
        {
          sourceInfo,
          flakeDir,
          callerInputs,
          outputs,
        }:
        outputs
        // sourceInfo
        // {
          outPath = flakeDir;
          inputs = callerInputs;
          inherit outputs sourceInfo;
          _type = "flake";
        };

      evalFlake =
        {
          sourceInfo,
          flakeDir,
          upLock,
          nodeName,
          levelFollows,
          deepFollows,
          omit,
          rootInputs ? null,
          lockOwner ? null,
          # the source and dir of the flake owning upLock
          ownerSource,
        }:
        let
          raw = import (flakeDir + "/flake.nix");
          # `self` is no input: nix reads its `submodules` and `lfs` as how to
          # fetch the flake itself. an outputs argument that inputs leaves
          # out comes from the registry, and nix locks it all the same
          ownInputs = removeAttrs (raw.inputs or { }) [ "self" ];
          lockedInputs = if upLock != null then upLock.nodes.${nodeName}.inputs or { } else { };
          implicitInputs = removeAttrs (intersectAttrs (builtins.functionArgs raw.outputs) lockedInputs) (
            [ "self" ] ++ attrNames ownInputs
          );
          declaredInputs = ownInputs // mapAttrs (_: _: { }) implicitInputs;

          # project follows onto each side, keep only names that side has
          # bare follow reaches both; `flake:`/`tack:` reaches just one
          tackCall = tackCallFor {
            dir = flakeDir;
            inherit omit levelFollows deepFollows;
            flakeNames = declaredInputs;
          };
          flakeLevel = intersectAttrs declaredInputs (followNodesForSide {
            side = "flake";
            policy = levelFollows;
          });

          # deep follows pass down raw, so each descendant re-projects per side
          callerNodes = mkCallerNodes {
            inherit
              upLock
              nodeName
              deepFollows
              omit
              ;
            rawInputs = declaredInputs;
            levelOverrides = flakeLevel;
            selfFollowed = (levelFollows.selfFollowed or { }).flake or [ ];
            rootInputs = if rootInputs == null then callerNodes else rootInputs;
            lockOwner = if lockOwner == null then node else lockOwner;
            inherit ownerSource;
          };
          callerInputs = mapAttrs (_: node: node.value) callerNodes;

          # upstream declares its outputs forward tackOverrides; a closed `{ self }:`
          # would throw on the extra kwarg, so forward only when declared
          forward = tackCall.supportsOverrides && (tackCall.needed || forcedMode != null);
          extraArgs = if forward then { tackOverrides = tackCall.overrides; } else { };

          outputs = raw.outputs (callerInputs // extraArgs // { self = result; });

          result = tackCall.report (mkFlakeResult {
            inherit
              sourceInfo
              flakeDir
              callerInputs
              outputs
              ;
          });

          node = {
            value = result;
            inputs = callerNodes;
            inherit (tackCall) warnings;
            # flake inputs locked to the empty file, which only stand in for its
            # same-named pins (see flakeInputs), so a bare walk takes the pin quietly
            placeholders = filter (
              n:
              !(flakeLevel ? ${n})
              && upLock != null
              && (
                let
                  ref = (upLock.nodes.${nodeName}.inputs or { }).${n} or null;
                  # a dead-end follows path throws when the input is used, not here
                  child = tryEval (resolveSpec {
                    inherit upLock;
                    spec = ref;
                  });
                in
                ref != null
                && child.success
                && (upLock.nodes.${child.value}.locked.narHash or null) == emptyFileHash
              )
            ) (attrNames declaredInputs);
            # its tack pins, as its resolver resolves them with the overrides it's given
            tackInputs = tackNodesOf {
              dir = flakeDir;
              inherit tackCall;
              upstream = upstreamResolver {
                dir = flakeDir;
                inherit tackCall forward;
              };
            };
          };
        in
        node;

      evalTransitive =
        {
          upLock,
          nodeName,
          sourceInfo,
          dir,
          follows,
          omit,
          rootInputs,
          lockOwner,
          ownerSource,
        }:
        evalFlake {
          inherit
            upLock
            nodeName
            sourceInfo
            omit
            rootInputs
            lockOwner
            ownerSource
            ;
          flakeDir = sourceInfo.outPath + (if dir == null then "" else "/" + dir);
          levelFollows = follows;
          deepFollows = follows;
        };

      evalTopFlake =
        {
          sourceInfo,
          name,
          pin,
          omit,
        }:
        let
          flakeDir = sourceInfo.outPath + (if pin ? dir then "/" + pin.dir else "");
          upLockPath = flakeDir + "/flake.lock";
          upLock = if pathExists upLockPath then fromJSON (readFile upLockPath) else null;
          rootNode = if upLock != null then upLock.root else null;
          f = followsFor { inherit name pin; };
        in
        builtins.seq omit (evalFlake {
          inherit
            sourceInfo
            flakeDir
            upLock
            omit
            ;
          nodeName = rootNode;
          levelFollows = f.level;
          deepFollows = f.deep;
          ownerSource = {
            inherit sourceInfo;
            subdir = pin.dir or "";
          };
        });

      evalFetch =
        {
          sourceInfo,
          name,
          pin,
          subdir,
          omit,
        }:
        let
          path = sourceInfo.outPath + subdir;
          f = followsFor { inherit name pin; };
          # a fetch drill-in is tack-only
          tackCall = tackCallFor {
            dir = path;
            inherit omit;
            levelFollows = f.level;
            deepFollows = f.deep;
          };
          # a forced fetch_mode reaches its pins as it does a flake pin's
          forward = tackCall.supportsOverrides && (tackCall.needed || forcedMode != null);
          resolver = upstreamResolver {
            dir = path;
            inherit tackCall forward;
          };
        in
        # only override tack files within a `fetch`, since there's no flake.lock
        builtins.seq omit {
          value = tackCall.report (
            if forward then
              let
                upstream = import (path + "/.tack");
              in
              # old resolvers return a plain attrset, not a callable functor
              if upstream ? __functor then
                resolver // { outPath = path; }
              else if tackCall.direct then
                trace "tack: ${toString path}: upstream .tack predates override support; overrides will not reach it" path
              else
                path
            else
              path
          );
          inputs = { };
          inherit (tackCall) warnings;
          tackInputs = tackNodesOf {
            dir = path;
            inherit tackCall;
            upstream = resolver;
          };
        };

      loadPin =
        { name, pin }:
        let
          pinType =
            pin.type or (
              if pin ? flake then (if pin.flake then "flake" else "fetch") else (pins.tack or { }).type or "flake"
            );
          omit = omitsFor { inherit name pin; };
          follows = checkFollowKeys {
            follows = pin.follows or { };
            location = "inputs.${name}.follows";
          };
          excludeFollow = validateInputNames {
            value = pin.exclude_follow or [ ];
            location = "inputs.${name}.exclude_follow";
          };
          bare =
            key:
            let
              m = match "(flake|tack):(.*)" key;
            in
            if m == null then key else elemAt m 1;
          warnings =
            map
              (
                key:
                "tack: inputs.${name}.follows.${key} = \"${follows.${key}}\" does nothing, that is ${name}'s own ${bare key}; to keep it from an [all_follow] rule, use exclude_follow = [ \"${key}\" ]"
              )
              (sameEdgeOf {
                inherit name pin;
              })
            ++ (
              if pinType == "fixed" then
                map (key: "tack: inputs.${name}.${key} does nothing, a fixed pin has no inputs") (
                  filter (key: pin ? ${key}) [
                    "follows"
                    "exclude_follow"
                    "omit_inputs"
                    "keep_inputs"
                  ]
                )
              else
                [ ]
            );
          withWarnings = node: node // { warnings = warnings ++ node.warnings or [ ]; };
        in
        warnAll warnings (
          withWarnings (
            builtins.deepSeq
              [
                omit
                follows
                excludeFollow
              ]
              (
                if pinType == "fixed" then
                  inputNode (fetchFixed {
                    inherit name;
                    entry = lock.${name};
                  })
                else
                  let
                    sourceInfo =
                      if (pin.patches or [ ]) == [ ] then fetchPin name else fetchPatched { inherit name pin; };
                    subdir = if pin ? dir then "/" + pin.dir else "";
                    node = lock.${name} or { };
                  in
                  if pinType == "flake" then
                    evalTopFlake {
                      inherit
                        sourceInfo
                        name
                        pin
                        omit
                        ;
                    }
                  # archive is only locked for trees without .tack
                  else if
                    pinFetchMode pin == "build" && node.archive or null != null && (pin.patches or [ ]) == [ ]
                  then
                    inputNode (fetchArchive node + subdir)
                  else
                    evalFetch {
                      inherit
                        sourceInfo
                        name
                        pin
                        subdir
                        omit
                        ;
                    }
              )
          )
        );

      # undeclared lock entries are synthesised into toplevels by auto-dedup
      # only when referenced as [all_follow] targets
      autoTargets = listToAttrs (
        map (target: {
          name = target;
          value = true;
        }) (attrValues all_follow)
      );
      autoNames = filter (n: !(declared ? ${n}) && !(topFollows ? ${n}) && autoTargets ? ${n}) (
        attrNames lock
      );
      autoPin =
        name:
        let
          sourceInfo = fetchPin name;
          pin = { };
          omit = omitsFor { inherit name pin; };
        in
        if pathExists (sourceInfo.outPath + "/flake.nix") then
          evalTopFlake {
            inherit
              sourceInfo
              name
              pin
              omit
              ;
          }
        else
          inputNode sourceInfo;

      baseNodes =
        (mapAttrs (name: pin: loadPin { inherit name pin; }) declared)
        // listToAttrs (
          map (name: {
            inherit name;
            value = autoPin name;
          }) autoNames
        )
        // resolveFollows topFollows;

      nodes =
        baseNodes
        // mapAttrs (
          name: cand: if isPlaceholder cand then baseNodes.${name} else inputNode cand
        ) flakeCandidates
        // mapAttrs (_: inputNode) pinOverrides;

      self = mapAttrs (_: node: node.value) nodes;

      baseMeta =
        mapAttrs (name: _: pinMeta name) (removeAttrs self (attrNames pinOverrides ++ attrNames topFollows))
        // mapAttrs (_: target: {
          type = "follows";
          follows = target;
        }) (removeAttrs topFollows (attrNames pinOverrides));

      selfMeta = removeAttrs (
        baseMeta
        // mapAttrs (
          name: cand: if isPlaceholder cand then baseMeta.${name} else { type = "flake"; }
        ) flakeCandidates
        // mapAttrs (name: _: inheritedOverrideMeta.${name} or { type = "upstream"; }) pinOverrides
      ) inheritedOmitted;
    in
    if nestDepth > maxNestDepth then
      throw "tack: follows nest deeper than ${toString maxNestDepth} projects at ${toString resolverDir}, a nesting cycle whose follows never close"
    else
      builtins.seq all_omit_inputs (
        builtins.seq
          (checkFollowKeys {
            follows = all_follow;
            location = "all_follow";
          })
          (
            self
            // {
              _meta = selfMeta;
              _patched = ownPatched // {
                _nested = nestedPatched // {
                  recurseForDerivations = true;
                };
                # follows from a consumer (see followStep), skipped by nix-build
                __tack_nodes = nodes;
                # what this resolver's own config does to no effect; each
                # node holds its own
                __tack_warnings = ruleWarnings;
              };
              __functor = _: { ... }@args: call ({ inherit resolverDir; } // args);
            }
          )
      );
in
call { }
