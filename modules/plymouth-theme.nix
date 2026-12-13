{ pkgs }:
# Purely generated VEXEL OS Plymouth theme ("vexel-frappe") using Plymouth's script plugin.
# Renders crisp SVG->PNG assets at Nix build time (zero binary blobs in git) with full
# LUKS2 passphrase prompt support matching Catppuccin Frappé.
let
  logoSvg = pkgs.writeText "vexel-logo.svg" ''
    <svg xmlns="http://www.w3.org/2000/svg" width="360" height="110" viewBox="0 0 360 110">
      <rect x="10" y="15" width="76" height="76" rx="18" fill="#383c4e" stroke="#ca9ee6" stroke-width="3"/>
      <path d="M31 35 L48 73 L65 35" fill="none" stroke="#ca9ee6" stroke-width="7" stroke-linecap="round" stroke-linejoin="round"/>
      <circle cx="48" cy="34" r="3.5" fill="#c6d0f5"/>
      <text x="106" y="57" fill="#c6d0f5" font-family="DejaVu Sans, sans-serif" font-size="34" font-weight="700" letter-spacing="3">VEXEL OS</text>
      <text x="108" y="81" fill="#aeb6d6" font-family="DejaVu Sans Mono, monospace" font-size="13" letter-spacing="2">NIXOS · WAYLAND</text>
    </svg>
  '';

  boxSvg = pkgs.writeText "vexel-box.svg" ''
    <svg xmlns="http://www.w3.org/2000/svg" width="380" height="52" viewBox="0 0 380 52">
      <rect x="1" y="1" width="378" height="50" rx="10" fill="#383c4e" stroke="#51576d" stroke-width="2"/>
    </svg>
  '';

  bulletSvg = pkgs.writeText "vexel-bullet.svg" ''
    <svg xmlns="http://www.w3.org/2000/svg" width="12" height="12" viewBox="0 0 12 12">
      <circle cx="6" cy="6" r="4.5" fill="#ca9ee6"/>
    </svg>
  '';

  barBgSvg = pkgs.writeText "vexel-bar-bg.svg" ''
    <svg xmlns="http://www.w3.org/2000/svg" width="260" height="6" viewBox="0 0 260 6">
      <rect x="0" y="0" width="260" height="6" rx="3" fill="#414559"/>
    </svg>
  '';

  barFgSvg = pkgs.writeText "vexel-bar-fg.svg" ''
    <svg xmlns="http://www.w3.org/2000/svg" width="260" height="6" viewBox="0 0 260 6">
      <rect x="0" y="0" width="260" height="6" rx="3" fill="#ca9ee6"/>
    </svg>
  '';

  plymouthScript = ''
    # Catppuccin Frappé Base (#303446) -> Crust (#232634)
    Window.SetBackgroundTopColor(0.188, 0.204, 0.275);
    Window.SetBackgroundBottomColor(0.137, 0.149, 0.204);

    logo.image = Image("logo.png");
    logo.sprite = Sprite(logo.image);
    logo.sprite.SetX(Window.GetWidth() / 2 - logo.image.GetWidth() / 2);
    logo.sprite.SetY(Window.GetHeight() * 0.38 - logo.image.GetHeight() / 2);
    logo.sprite.SetZ(10);

    bar_bg.image = Image("bar-bg.png");
    bar_bg.sprite = Sprite(bar_bg.image);
    bar_bg.x = Window.GetWidth() / 2 - bar_bg.image.GetWidth() / 2;
    bar_bg.y = Window.GetHeight() * 0.56;
    bar_bg.sprite.SetPosition(bar_bg.x, bar_bg.y, 10);

    bar_fg.orig = Image("bar-fg.png");
    bar_fg.sprite = Sprite();
    bar_fg.sprite.SetPosition(bar_bg.x, bar_bg.y, 11);

    fun progress_callback(duration, progress) {
      if (progress < 0.05) progress = 0.05;
      if (progress > 1.0) progress = 1.0;
      scaled = bar_fg.orig.Scale(Math.Int(bar_fg.orig.GetWidth() * progress), bar_fg.orig.GetHeight());
      bar_fg.sprite.SetImage(scaled);
    }
    Plymouth.SetBootProgressFunction(progress_callback);

    # LUKS2 encrypted disk passphrase dialog
    dialog = NULL;
    bullet.image = Image("bullet.png");
    box.image = Image("box.png");

    fun setup_dialog() {
      dialog.box = Sprite(box.image);
      dialog.box.SetX(Window.GetWidth() / 2 - box.image.GetWidth() / 2);
      dialog.box.SetY(Window.GetHeight() * 0.64);
      dialog.box.SetZ(20);
      dialog.prompt = Sprite();
      dialog.prompt.SetZ(21);
      dialog.bullets = [];
    }

    fun clear_dialog() {
      if (dialog != NULL) {
        dialog.box.SetOpacity(0);
        dialog.prompt.SetOpacity(0);
        for (i = 0; dialog.bullets[i]; i++) {
          dialog.bullets[i].SetOpacity(0);
        }
        dialog = NULL;
      }
    }

    fun password_callback(prompt_text, bullets) {
      if (dialog == NULL) setup_dialog();
      prompt_img = Image.Text(prompt_text, 0.776, 0.816, 0.961);
      dialog.prompt.SetImage(prompt_img);
      dialog.prompt.SetX(Window.GetWidth() / 2 - prompt_img.GetWidth() / 2);
      dialog.prompt.SetY(dialog.box.GetY() - 28);
      dialog.prompt.SetOpacity(1);
      dialog.box.SetOpacity(1);

      for (i = 0; dialog.bullets[i]; i++) {
        dialog.bullets[i].SetOpacity(0);
      }
      max_show = bullets;
      if (max_show > 20) max_show = 20;
      start_x = dialog.box.GetX() + 18;
      bullet_y = dialog.box.GetY() + (box.image.GetHeight() - bullet.image.GetHeight()) / 2;
      for (i = 0; i < max_show; i++) {
        if (!dialog.bullets[i]) {
          dialog.bullets[i] = Sprite(bullet.image);
          dialog.bullets[i].SetZ(22);
        }
        dialog.bullets[i].SetX(start_x + i * 16);
        dialog.bullets[i].SetY(bullet_y);
        dialog.bullets[i].SetOpacity(1);
      }
    }

    Plymouth.SetDisplayPasswordFunction(password_callback);
    Plymouth.SetDisplayNormalFunction(clear_dialog);
  '';
in
pkgs.runCommand "vexel-plymouth-theme"
  {
    nativeBuildInputs = [ pkgs.librsvg pkgs.dejavu_fonts ];
  }
  ''
    dir="$out/share/plymouth/themes/vexel-frappe"
    mkdir -p "$dir"

    export FONTCONFIG_FILE="${pkgs.makeFontsConf { fontDirectories = [ pkgs.dejavu_fonts ]; }}"
    rsvg-convert -o "$dir/logo.png" ${logoSvg}
    rsvg-convert -o "$dir/box.png" ${boxSvg}
    rsvg-convert -o "$dir/bullet.png" ${bulletSvg}
    rsvg-convert -o "$dir/bar-bg.png" ${barBgSvg}
    rsvg-convert -o "$dir/bar-fg.png" ${barFgSvg}

    cat > "$dir/vexel-frappe.script" <<'EOF'
    ${plymouthScript}
    EOF

    cat > "$dir/vexel-frappe.plymouth" <<EOF
    [Plymouth Theme]
    Name=VEXEL OS Frappé
    Description=Minimal Catppuccin Frappé boot splash and LUKS2 prompt for VEXEL OS
    ModuleName=script

    [script]
    ImageDir=$dir
    ScriptFile=$dir/vexel-frappe.script
    EOF
  ''
