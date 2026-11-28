{
  description = "";

  # let flake consumers override pins (`follows = "empty"` falls back to tack)
  # inputs = {
  #   empty = {
  #     url = "file:///dev/null";
  #     flake = false;
  #   };
  #   nixpkgs.follows = "empty";
  # };

  # `tack init` populates ./.tack with your pins
  outputs =
    { self, ... }@args:
    let
      inputs = (import ./.tack) {
        overrides = args.tackOverrides or { };
        flakeInputs = args;
      };
    in
    { };
}
