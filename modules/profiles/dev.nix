{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
  dev = cfg.profiles.dev;
in
{
  config = lib.mkIf (cfg.enable && dev.enable) (lib.mkMerge [
    {
      programs.neovim = {
        enable = lib.mkDefault true;
        viAlias = lib.mkDefault true;
        vimAlias = lib.mkDefault true;
      };

      environment.systemPackages = with pkgs; [
        git
        gh
        lazygit
        ripgrep
        fd
        fzf
        bat
        eza
        jq
        tmux
        rsync
        nix-output-monitor
        pkg-config
        gcc
        clang
        rustc
        cargo
        rustfmt
        clippy
        go
        nodejs
        python3
      ];
    }

    (lib.mkIf (dev.containers == "podman") {
      virtualisation.podman = {
        enable = lib.mkDefault true;
        dockerCompat = lib.mkDefault true;
        defaultNetwork.settings.dns_enabled = lib.mkDefault true;
      };
    })

    (lib.mkIf (dev.containers == "docker") {
      virtualisation.docker.enable = lib.mkDefault true;
    })
  ]);
}
