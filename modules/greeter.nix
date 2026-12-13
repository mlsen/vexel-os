{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
  vexelDePkg = config.programs.vexel.package;
  sessionCmd =
    if cfg.greeter.sessionCommand != null
    then cfg.greeter.sessionCommand
    else "${vexelDePkg}/bin/vexel-wm";

  # Small launcher script avoids quote-escaping fragility in greetd's TOML config
  greeterSessionWrapper = pkgs.writeShellScript "vexel-greeter-session" ''
    export XDG_CURRENT_DESKTOP=VEXEL
    export XDG_SESSION_TYPE=wayland
    export VEXEL_THEMES_DIR="${vexelDePkg}/share/vexel/themes"
    export VEXEL_LOCALES_DIR="${vexelDePkg}/share/vexel/locales"
    exec "${vexelDePkg}/bin/vexel-wm" \
      --config /etc/vexel/vexel.kdl \
      --theme "${cfg.theme}" \
      --greeter "${cfg.package}/bin/vexel-greeter --theme ${cfg.theme} --session-cmd ${sessionCmd}"
  '';
in
{
  config = lib.mkIf (cfg.enable && cfg.greeter.enable) {
    services.greetd = {
      enable = lib.mkDefault true;
      useTextGreeter = lib.mkDefault false;
      settings = {
        default_session = {
          command = lib.mkDefault "${greeterSessionWrapper}";
          user = lib.mkDefault "greeter";
        };
      } // lib.optionalAttrs (cfg.greeter.autoLoginUser != null) {
        initial_session = {
          command = lib.mkDefault sessionCmd;
          user = cfg.greeter.autoLoginUser;
        };
      };
    };

    # Ensure the greetd user can open DRM/KMS and libinput devices cleanly
    users.users.greeter = {
      extraGroups = [ "video" "input" "render" ];
    };

    # Unlock GNOME Keyring & GCR SSH agent seamlessly on login
    security.pam.services.greetd.enableGnomeKeyring = lib.mkDefault true;

    # Prevent getty@tty1 from racing greetd or flashing a login prompt on tty1
    systemd.services."getty@tty1".enable = lib.mkDefault false;

    # Keep tty1 completely silent so no kernel/systemd/login text bleeds into the Wayland greeter
    systemd.services.greetd = {
      conflicts = [ "getty@tty1.service" ];
      after = [ "plymouth-quit.service" "systemd-user-sessions.service" ];
      serviceConfig = {
        Type = lib.mkForce "simple";
        StandardInput = "tty";
        StandardOutput = lib.mkForce "null";
        StandardError = lib.mkForce "journal";
        TTYReset = true;
        TTYVHangup = true;
        TTYVTDisallocate = true;
      };
    };
  };
}
