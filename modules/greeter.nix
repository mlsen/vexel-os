{ config, lib, pkgs, ... }:
let
  cfg = config.vexelOs;
  vexelDePkg = config.programs.vexel.package;
  sessionCmd =
    if cfg.greeter.sessionCommand != null
    then cfg.greeter.sessionCommand
    else "${vexelDePkg}/bin/vexel-wm";

  # Wrap the user session in a store script so greetd/vexel-greeter pass a single argument
  # without shell-quoting fragility and standard NixOS profile/Wayland env vars are set.
  userSessionWrapper = pkgs.writeShellScript "vexel-user-session" ''
    if [ -r /etc/profile ]; then
      . /etc/profile
    fi
    export XDG_CURRENT_DESKTOP="''${XDG_CURRENT_DESKTOP:-VEXEL}"
    export XDG_SESSION_TYPE="''${XDG_SESSION_TYPE:-wayland}"
    exec ${sessionCmd}
  '';

  # Small launcher script avoids quote-escaping fragility in greetd's TOML config
  greeterSessionWrapper = pkgs.writeShellScript "vexel-greeter-session" ''
    export XDG_CURRENT_DESKTOP=VEXEL
    export XDG_SESSION_TYPE=wayland
    export VEXEL_THEMES_DIR="${vexelDePkg}/share/vexel/themes"
    export VEXEL_LOCALES_DIR="${vexelDePkg}/share/vexel/locales"
    export VEXEL_SESSIONS_DIRS="${config.services.displayManager.sessionData.desktops}/share/wayland-sessions:/run/current-system/sw/share/wayland-sessions"
    exec "${vexelDePkg}/bin/vexel-wm" \
      --config /etc/vexel/vexel.kdl \
      --theme ${lib.escapeShellArg cfg.theme} \
      --greeter "${cfg.package}/bin/vexel-greeter --theme ${lib.escapeShellArg cfg.theme} --session-cmd ${userSessionWrapper}"
  '';
in
{
  config = lib.mkIf (cfg.enable && cfg.greeter.enable) {
    environment.pathsToLink = [ "/share/wayland-sessions" ];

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
          command = lib.mkDefault "${userSessionWrapper}";
          user = cfg.greeter.autoLoginUser;
        };
      };
    };

    # Ensure the greetd user can open DRM/KMS and libinput devices cleanly
    users.users.greeter = {
      extraGroups = [ "video" "input" "render" ];
    };

    # Private state directory for vexel-greeter (last logged-in user)
    systemd.tmpfiles.rules = [
      "d /var/lib/vexel-greeter 0700 greeter greeter -"
    ];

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
