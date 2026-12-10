# tack

tack is a full-featured, user-focused pinning system for nix inputs.

it provides:
- declarative inputs from any nix-compatible source
- easy and convenient management of updates and rollbacks
- mechanisms for following branches, tags, fixed inputs
- automated patch following
- input grouping
- user-defined shorturls (like `myforge:someuser/somerepo`)
- commit signing verification

and much, much more.

to learn more about what tack is and what it offers, check out the [documentation](https://docs.manic.systems/tack).

## completions

The Nix package installs completions for Bash, Zsh, Fish and Nushell. To set
them up by hand, have your shell evaluate the script `tack completion` prints.

| shell      | setup                                                             |
|------------|-------------------------------------------------------------------|
| bash       | `eval "$(tack completion bash)"`                                  |
| zsh        | `eval "$(tack completion zsh)"`                                   |
| fish       | `tack completion fish \| source`                                  |
| nu         | `tack completion nu \| save tack.nu`, then `source` it            |
| elvish     | `eval (tack completion elvish \| slurp)`                          |
| powershell | `tack completion powershell \| Out-String \| Invoke-Expression`   |

The scripts complete subcommands, flags and the pins and groups in the nearest
`pins.toml`. `COMPLETE=<shell> tack` prints the same script, and is what a
packager can use to write completion files at build time.

zsh needs `compinit` first (`autoload -Uz compinit && compinit`), which most
`.zshrc` files already run.

## binary cache

cache.manic.systems offers a substituter that should contain the latest tack.

```nix
nix.settings = {
  extra-substituters = [ "https://cache.manic.systems" ];
  extra-trusted-public-keys = [
    "cache.manic.systems-1:s6OZanN8Us8vRi0jVivP3qlMn0cYHBjBALKrNe5nH8s="
  ];
};
```

## license

EUPL-1.2. see [LICENSE](LICENSE)
