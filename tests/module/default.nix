# SPDX-License-Identifier: EUPL-1.2

# evaluates the nixos and nix-darwin modules against stubs that declare only the
# environment options each host offers, so a module setting the other host's
# option fails as undefined
{
  lib,
  pkgs,
  self,
}:
let
  inherit (lib) mkOption types;

  stubs = {
    nixos = {
      options.environment = {
        systemPackages = mkOption { type = types.listOf types.package; };
        sessionVariables = mkOption {
          type = types.attrsOf types.str;
          default = { };
        };
      };
    };
    darwin = {
      options.environment = {
        systemPackages = mkOption { type = types.listOf types.package; };
        variables = mkOption {
          type = types.attrsOf types.str;
          default = { };
        };
      };
    };
  };

  envVars = {
    nixos = "sessionVariables";
    darwin = "variables";
  };

  modules = {
    nixos = self.nixosModules.default;
    darwin = self.darwinModules.default;
  };

  eval =
    {
      class,
      module ? modules.${class},
      cfg,
    }:
    (lib.evalModules {
      inherit class;
      modules = [
        module
        stubs.${class}
        { _module.args.pkgs = pkgs; }
        { programs.tack = cfg; }
      ];
    }).config.environment;

  check =
    class:
    let
      on = eval {
        inherit class;
        cfg = {
          enable = true;
          nixConfTokens = true;
        };
      };
      off = eval {
        inherit class;
        cfg.enable = true;
      };
    in
    assert on.${envVars.${class}}.TACK_NIX_CONF_TOKENS == "1";
    assert
      map (p: p.name) on.systemPackages == [ self.packages.${pkgs.stdenv.hostPlatform.system}.tack.name ];
    assert !(off.${envVars.${class}} ? TACK_NIX_CONF_TOKENS);
    true;

  crossClass =
    class: module:
    !(builtins.tryEval
      (eval {
        inherit class module;
        cfg.enable = true;
      }).systemPackages
    ).success;
in
assert check "nixos";
assert check "darwin";
assert crossClass "darwin" modules.nixos;
assert crossClass "nixos" modules.darwin;
true
