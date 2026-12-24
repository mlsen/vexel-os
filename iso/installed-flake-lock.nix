{ self, inputs }:
# flake.lock for the /etc/nixos that vexel-install writes: the system it installs comes from
# the sources on this medium, and the lock names the same revisions on GitHub. Without it the
# first rebuild fetches whatever is newest, a change to configuration.nix turns into a system
# update, and a normal user cannot rebuild at all because the lock file cannot be written.
#
# `null` when there is no such revision: a medium built from uncommitted changes, or with
# other inputs than the ones in ../flake.lock (`--override-input`).
let
  lock = builtins.fromJSON (builtins.readFile ../flake.lock);
  rootInputs = lock.nodes.${lock.root}.inputs;

  asLocked = name: input:
    (input.narHash or null) == lock.nodes.${rootInputs.${name}}.locked.narHash;

  # `follows` paths start at the root, and this flake is one level further down now.
  below = builtins.mapAttrs (_: target:
    if builtins.isList target then [ "vexel-os" ] ++ target else target);
  moved = builtins.mapAttrs (_: node:
    node // (if node ? inputs then { inputs = below node.inputs; } else { }));

  source = {
    type = "github";
    owner = "mlsen";
    repo = "vexel-os";
  };
in
if !(self ? rev) || !(builtins.all (name: asLocked name inputs.${name}) (builtins.attrNames inputs))
then null
else builtins.toJSON {
  version = lock.version;
  root = "root";
  nodes = moved (removeAttrs lock.nodes [ lock.root ]) // {
    # The inputs of the flake.nix in crates/vexel-install/src/generator.rs. The installer adds
    # nixos-hardware when it uses a profile from there.
    root.inputs = {
      vexel-os = "vexel-os";
      nixpkgs = [ "vexel-os" "nixpkgs" ];
      disko = [ "vexel-os" "disko" ];
    };
    vexel-os = {
      inputs = below rootInputs;
      locked = source // { inherit (self) rev narHash lastModified; };
      original = source // { ref = "stable"; };
    };
  };
}
