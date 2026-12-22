# VEXEL OS — Architektur- & Umsetzungsplan (v1)

> **Eine leichtgewichtige, durchdesignte Linux-Desktop-Distribution auf 100 % echtem NixOS-Fundament — angetrieben von VEXEL DE, einem nativen Rust-Installer (`vexel-install`) und einem nahtlosen Login-Screen (`vexel-greeter`).**

---

## 1. Leitprinzipien & Abgrenzung zu `vexel-de`

| Repo | Rolle | Verantwortlichkeit |
|---|---|---|
| **`vexel-de`** *(bestehend)* | Distro-agnostisches Desktop Environment | `vexel-wm`, `vexel-shell`, `vexel-ui`, `vexel-protocol`, `vexel-i18n`, Core-Apps (`vexel-files`, `vexel-term`, `vexel-edit`, `vexel-store`, `vexel-settings`, `vexel-lock`, …), schlankes `nixosModules.vexel` |
| **`vexel-os`** *(neues Repo)* | Opinionated NixOS-Distribution | `nixosModules.vexel-os` + Profile, `vexel-install` (GUI-Installer), `vexel-greeter` (`greetd`-Login), `disko`-Layouts, `/etc/nixos`-Flake-Templates, Offline-Installer-ISO, `install-vm` (QEMU-Testumgebung) |

### Zentrale Design-Entscheidungen
1. **100 % echtes NixOS:** Kein eigener Fork von `nixpkgs`, keine proprietären Paket-Repos. Ein installiertes VEXEL OS besitzt eine saubere, transparente Flake in `/etc/nixos/flake.nix`, die jederzeit per CLI (`nixos-rebuild`, `nh`) **und** per GUI (`vexel-store` Update/Rollback) verwaltet werden kann.
2. **Synergie mit `vexel-store`:** [crates/vexel-store/src/backend.rs](file:///home/ml/Code/vexel-de/crates/vexel-store/src/backend.rs#L1538-L1600) erkennt bereits `/etc/nixos/flake.nix`, `flake.lock`, Generationen und `/etc/os-release` (`PRETTY_NAME`) und bietet System-Update & Rollback. VEXEL OS erzeugt exakt dieses Ziel-Layout.
3. **Einheitliche Optik vom Boot bis zum Desktop:** `vexel-install` und `vexel-greeter` nutzen `vexel-ui` + VEXEL-Themes (`tiny-skia` + `cosmic-text` + `smithay-client-toolkit`, kein Qt/Electron/GTK-Ballast).
4. **Offline-fähig & schnell:** Das Live-ISO enthält das vorgebaute Base-System-Closure + lokale Flake-Inputs, sodass eine Standard-Installation auch **ohne Internet in ~1–2 Minuten** durchläuft.

---

## 2. Gesamtarchitektur

```mermaid
flowchart TD
    subgraph RepoDE["Repo: vexel-de (Upstream Input)"]
        DE["vexel-wm · vexel-shell · Core-Apps"]
        UI["vexel-ui · vexel-protocol · vexel-i18n"]
        MOD_DE["nixosModules.vexel"]
    end

    subgraph RepoOS["Repo: vexel-os (Neues Distro-Repo)"]
        MOD_OS["nixosModules.vexel-os<br/>Base · Profiles · Hardware · Branding"]
        DISKO["disko-Layouts<br/>Btrfs (@,@home,@nix,@log) / ext4<br/>+ optional LUKS2"]
        INST["crates/vexel-install<br/>Nativer Wayland GUI-Wizard"]
        GRT["crates/vexel-greeter<br/>Nativer greetd-Login-Screen"]
        ISO["VEXEL OS Live-/Installer-ISO<br/>(inkl. Offline-Base-Closure)"]
        VM["apps.install-vm<br/>QEMU + OVMF UEFI + 32 GiB NVMe"]
    end

    subgraph Installed["Installiertes Bare-Metal-System (/etc/nixos)"]
        FLAKE["flake.nix + flake.lock"]
        CONF["configuration.nix (User)"]
        HW["hardware-configuration.nix"]
        DISK["disko.nix"]
        MGD["vexel-managed.nix (GUI-safe)"]
    end

    MOD_DE --> MOD_OS
    UI --> INST
    UI --> GRT
    DE --> ISO
    MOD_OS --> ISO
    INST --> ISO
    GRT --> MOD_OS
    ISO --> VM
    INST -- "generiert + disko + nixos-install" --> Installed
    DISKO --> DISK
```

---

## 3. Repository-Struktur (`vexel-os`)

```text
vexel-os/
├── flake.nix                      # Inputs: nixpkgs, vexel-de, disko, nixos-hardware
├── flake.lock
├── Cargo.toml                     # Workspace: vexel-install, vexel-greeter
├── Cargo.lock
├── crates/
│   ├── vexel-install/             # Nativer Wayland GUI-Installer (vexel-ui)
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── main.rs            # Wayland-App, Wizard-State-Machine
│   │       ├── ui.rs              # 6-Schritt-Wizard, Disk-Karten, Config-Preview, Live-Log
│   │       ├── probe.rs           # lsblk, lspci (GPU), Akku/Laptop, Netzwerk, UEFI-Check
│   │       ├── generator.rs       # Rendert flake.nix, configuration.nix, disko.nix, vexel-managed.nix
│   │       └── runner.rs          # Streaming-Executor (disko, nixos-generate-config, nixos-install)
│   └── vexel-greeter/             # Nativer greetd Wayland-Login-Screen (vexel-ui + wlr-layer-shell)
│       ├── Cargo.toml
│       └── src/
│           ├── main.rs            # Multi-Monitor-Layer-Surfaces, Uhr, User-/Passwort-Card, Power
│           └── greetd.rs          # Length-prefixed JSON IPC über $GREETD_SOCK
├── modules/
│   ├── default.nix                # nixosModules.vexel-os (Hauptmodul mit options.vexelOs.*)
│   ├── base.nix                   # Bootloader, PipeWire, NetworkManager, Bluetooth, Printing, zram, nh
│   ├── branding.nix               # system.nixos.distroName = "VEXEL OS", Plymouth-Splash, os-release
│   ├── greeter.nix                # services.greetd -> vexel-wm --greeter -> vexel-greeter
│   ├── hardware.nix               # Auto-GPU (amd/intel/nvidia), Microcode, Firmware, Laptop-Tuning
│   └── profiles/
│       ├── desktop.nix            # Firefox, Medien-Codecs, Fonts, Flatpak optional
│       ├── dev.nix                # Git, Rust/Go/Node, Neovim, Podman/Docker, CLI-Suite
│       └── gaming.nix             # Steam, Gamemode, MangoHud, 32-bit Vulkan/Mesa
├── disko/
│   ├── btrfs.nix                  # UEFI ESP (1 GiB) + Btrfs (@, @home, @nix, @log, compress=zstd)
│   ├── btrfs-luks.nix             # UEFI ESP (1 GiB) + LUKS2 -> Btrfs Subvolumes
│   ├── ext4.nix                   # UEFI ESP (1 GiB) + ext4
│   └── ext4-luks.nix              # UEFI ESP (1 GiB) + LUKS2 -> ext4
├── iso/
│   ├── default.nix                # Bootbares VEXEL OS Live-/Installer-ISO
│   ├── base-closure.nix           # Kanonische Base-Config für Offline-Store-Closure
│   └── install-vm.nix             # QEMU/KVM + OVMF UEFI + persistente/frische 32-GiB-Disk
└── docs/
    └── INSTALL.md
```

### Abhängigkeit zu `vexel-ui` / `vexel-protocol` / `vexel-i18n`
- **Lokales Verzeichnis-Layout:** `~/Code/vexel/vexel-de` und `~/Code/vexel/vexel-os` nebeneinander (GitHub: `github:mlsen/vexel-de` und `github:mlsen/vexel-os`).
- In `vexel-os/Cargo.toml` werden `vexel-ui`, `vexel-protocol` und `vexel-i18n` über Git-Dependency auf `https://github.com/mlsen/vexel-de` eingebunden (gepinnt auf denselben Commit wie `inputs.vexel-de` in `flake.lock`).
- Im Nix-Build (`flake.nix`) werden sie deterministisch per `rustPlatform.buildRustPackage` + `cargoLock.outputHashes` (oder `vendor` über `inputs.vexel-de`) gebaut.
- Für lokale Parallel-Entwicklung an beiden Repos kann `vexel-os` eine optionale (gitignored) `.cargo/config.toml` mit `[patch."https://github.com/mlsen/vexel-de"]` auf `../vexel-de/crates/...` nutzen — so greifen Änderungen in `vexel-ui` ohne Push sofort lokal.

> [!NOTE]
> Kleine, saubere Erweiterung in `vexel-de` benötigt: Ein minimales `--greeter <cmd>`-Flag in `vexel-wm` (ca. 30–50 Zeilen), das `vexel-wm` ohne `vexel-shell`, ohne User-Keybinds/Startmenü startet, aber mit vollem DRM/KMS, Multi-Monitor, EDID-Auto-DPI, Cursor und `wlr-layer-shell` — und sich beendet, sobald der Greeter erfolgreich eine Session startet.

---

## 4. Das VEXEL OS NixOS-Modul (`nixosModules.vexel-os`)

Statt 300 Zeilen Boilerplate in `/etc/nixos/configuration.nix` sieht eine frisch installierte User-Config super aufgeräumt aus:

```nix
# /etc/nixos/configuration.nix
{ ... }:
{
  imports = [
    ./hardware-configuration.nix
    ./disko.nix
    ./vexel-managed.nix
  ];

  vexelOs = {
    enable = true;
    hostName = "thinkpad";
    timeZone = "Europe/Berlin";
    locale = "de_DE.UTF-8";
    keyboard = {
      layout = "us,de";
      variant = "altgr-intl,";
      options = "caps:escape";
    };
    theme = "slate-carbon";

    hardware = {
      gpu = "intel";       # "auto" | "amd" | "intel" | "nvidia" (hybrid: plus hardware.prime)
      laptop = true;       # thermald, power-profiles-daemon, upower, lid-defaults
    };

    profiles = {
      desktop.enable = true;
      dev.enable = true;
      gaming.enable = false;
    };

    greeter = {
      enable = true;
      autoLoginUser = null; # oder "ml"
    };
  };

  users.users.ml = {
    isNormalUser = true;
    description = "ml";
    extraGroups = [ "wheel" "video" "input" "audio" "networkmanager" ];
    hashedPasswordFile = "/etc/vexel/passwords/ml"; # oder initialHashedPassword
  };

  system.stateVersion = "26.11";
}
```

### Aufgabenteilung in `/etc/nixos/`
- **`flake.nix` + `flake.lock`:** Bindet `nixpkgs`, `vexel-os` (inkl. `vexel-de`) und `disko` ein. Kompatibel mit `vexel-store` → **Updates & Rollbacks funktionieren sofort per Klick**.
- **`configuration.nix`:** Gehört dem User (kurz, lesbar, editierbar).
- **`disko.nix`:** Deklaratives Partitions- & Dateisystem-Layout (vom Installer erzeugt).
- **`hardware-configuration.nix`:** Kernel-Module & Initrd-Treiber aus `nixos-generate-config --no-filesystems` (Dateisysteme kommen sauber aus `disko.nix`, keine Konflikte!).
- **`vexel-managed.nix`:** Reservierte Datei für künftige deklarative GUI-Änderungen aus `vexel-settings` / `vexel-store` (am Anfang ein leeres Modul `{ ... }: {}`).

---

## 5. Disk-Layout & Partitionierung (`disko`)

Der Installer unterstützt **UEFI (GPT)** mit 4 vorgefertigten, getesteten `disko`-Templates:

| Preset | Layout | Details |
|---|---|---|
| **Btrfs (Standard)** | `ESP` (1 GiB, FAT32, `/boot`) + `Btrfs` (Rest) | Subvolumes: `@` → `/`, `@home` → `/home`, `@nix` → `/nix` (`noatime`), `@log` → `/var/log`; Mount-Optionen `compress=zstd`, `noatime`, `space_cache=v2` |
| **Btrfs + LUKS2** | `ESP` (1 GiB, FAT32, `/boot`) + `LUKS2` (`cryptroot`, `allowDiscards = true`) → `Btrfs` | Gleiche Subvolumes, Passphrase wird sicher per `/tmp/vexel-luks.key` an `disko` übergeben und danach sofort gelöscht |
| **ext4 (Optional)** | `ESP` (1 GiB, FAT32, `/boot`) + `ext4` (`/`) | Maximal simpel & konservativ |
| **ext4 + LUKS2** | `ESP` (1 GiB, FAT32, `/boot`) + `LUKS2` → `ext4` | Verschlüsseltes ext4 |

- **Swap:** Standardmäßig `zramSwap.enable = true;` (schnell, SSD-schonend, kein fester Plattenplatz verschwendet; optional später Swapfile für Hibernation).
- **Bootloader:** `systemd-boot` (`boot.loader.systemd-boot.enable = true`, `configurationLimit = 15`, sauberes Generationen-Menü).

---

## 6. Nativer GUI-Installer (`vexel-install`)

Läuft direkt in der VEXEL Live-Session (gepinnt in der Taskbar + optionaler Willkommensdialog beim ISO-Boot: *„VEXEL OS ausprobieren“* vs. *„VEXEL OS installieren“*).

### Wizard-Ablauf (6 Schritte)
1. **Willkommen & Region:**
   - Sprache (`Deutsch` / `English`), Zeitzone (Default `Europe/Berlin`), Tastaturlayout (mit Live-Umschaltung via `vexel-ctl` & Test-Eingabefeld!), Theme-Vorschau.
2. **System-Check:**
   - Prüft automatisch: UEFI-Boot, Stromversorgung (Laptop-Hinweis), Netzwerkstatus (**Online** vs. **Offline-Modus verfügbar**), erkannte GPU (`lspci`) & Laptop-Formfaktor.
3. **Datenträger & Verschlüsselung:**
   - Karten-Liste aller Ziel-Laufwerke (`lsblk --json`: Modell, Größe, NVMe/SATA, bestehende Partitionen — das Boot-USB-Medium wird automatisch ausgefiltert/gesperrt!).
   - Dateisystem-Toggle: **Btrfs (Empfohlen)** / **ext4**.
   - Checkbox **Festplatte verschlüsseln (LUKS2)** + Passphrase-Eingabe & Bestätigung.
4. **Benutzer & Computer:**
   - Hostname, Benutzername (validiert), Vollständiger Name, Passwort (+ Bestätigung, lokal gehasht per `yescrypt` — niemals Klartext in `configuration.nix`), Checkbox *Automatisch anmelden*.
5. **Hardware & Profile:**
   - Vorbefüllte Hardware-Erkennung (GPU: AMD/Intel/NVIDIA, Laptop-Optimierungen — manuell übersteuerbar).
   - Profil-Checkboxen: *Base Desktop* (aktiv), *Entwicklung*, *Gaming*. *(Hinweis im Offline-Modus: Extra-Profile benötigen Internet; Base Desktop geht 100 % offline.)*
6. **Zusammenfassung, Config-Preview & Installation:**
   - Klare Warnung, welche Platte gelöscht wird.
   - **„Konfiguration anzeigen“-Button:** Zeigt die generierte `flake.nix`, `configuration.nix` und `disko.nix` im Scroll-Viewer.
   - Klick auf **„Jetzt installieren“** startet den privilegieren Runner (via `pkexec` / `vexel-polkit` oder Root-Helper):
     1. `disko --mode destroy,format,mount /tmp/vexel-install/disko.nix`
     2. `nixos-generate-config --no-filesystems --root /mnt`
     3. Schreiben von `/mnt/etc/nixos/{flake.nix,flake.lock,configuration.nix,disko.nix,vexel-managed.nix}`
     4. `nixos-install --root /mnt --no-root-passwd --flake ...` (mit Offline-Flags & lokalen Store-Inputs wenn offline)
     5. Fortschrittsphasen + aufklappbares Live-Log → **„Neu starten“**.

---

## 7. Nativer Login-Screen (`vexel-greeter`)

Architektur analog zu [crates/vexel-lock/src/main.rs](file:///home/ml/Code/vexel-de/crates/vexel-lock/src/main.rs):
- **Session-Integration:** `services.greetd` startet als User `greeter` den Command `vexel-wm --greeter vexel-greeter`.
- **Multi-Monitor-UI (`wlr-layer-shell`):**
  - Auf allen Monitoren: aktuelles VEXEL-Theme-Wallpaper (`render_theme_wallpaper`) + dezente Uhr/Datum.
  - Auf dem primären Monitor: zentrierte Login-Card (VEXEL OS Logo, Benutzer-Auswahl aus `/etc/passwd` UID ≥ 1000 mit letztem User vorausgewählt, Passwort-`TextInput` + Spinner, Tastaturlayout-Indikator/Umschalter, Session-Auswahl aus `/run/current-system/sw/share/wayland-sessions`).
  - Unten rechts: Power-Buttons (*Energie sparen*, *Neu starten*, *Herunterfahren* via `logind` D-Bus).
- **IPC (`greetd.rs`):** Natives `greetd`-Protokoll über `$GREETD_SOCK` (`create_session` → `post_auth_message_response` → `start_session(["vexel-wm"])`). PAM entsperrt dabei automatisch `gnome-keyring` (inkl. SSH-Agent).

---

## 8. Offline-ISO & Closure-Strategie

Damit `nixos-install --offline` **ohne einen einzigen Byte Download** funktioniert:
1. **`iso/base-closure.nix`** evaluiert ein kanonisches VEXEL-OS-Base-System (`vexelOs.enable = true`, `profiles.desktop.enable = true`, `systemd-boot`, `btrfs` + `ext4` + `luks` Initrd-Module, `vexel-greeter`, `vexel-de`).
2. **`iso/default.nix`** verankert:
   - das komplette Closure von `base-closure.config.system.build.toplevel` + `disko` + `nixos-install-tools` via `isoImage.storeContents` im SquashFS;
   - die exakten Flake-Input-Quellen (`nixpkgs`, `vexel-de`, `vexel-os`, `disko`, `nixos-hardware`) unter `/etc/vexel-os/offline-inputs/` (Symlinks in `/nix/store`) plus eine passende `flake.lock`.
3. **Installations-Ablauf im Offline-Modus:**
   - `vexel-install` ruft `nixos-install --offline --option substituters "" --flake /mnt/etc/nixos#<host> --override-input nixpkgs path:/etc/vexel-os/offline-inputs/nixpkgs ...` auf.
   - Danach bleibt in `/mnt/etc/nixos/flake.nix` die normale Online-URL stehen, sodass spätere Updates über `vexel-store` oder `nh os switch` ganz normal online funktionieren!

---

## 9. End-to-End Testworkflow (`nix run .#install-vm`)

Bevor du je echte Hardware riskierst, testen wir alles lokal in QEMU/KVM:
- **UEFI-Boot mit OVMF** (echtes `systemd-boot` + EFI-Variablen).
- **Zwei Startmodi:**
  - `nix run .#install-vm` → erstellt eine frische 32-GiB-`qcow2`-NVMe-Disk und bootet das Live-ISO (mit VirGL-3D wie in [nix/vm.nix](file:///home/ml/Code/vexel-de/nix/vm.nix)). Du klickst `vexel-install` durch, wählst Reboot — und QEMU bootet direkt von der frisch installierten NVMe in `vexel-greeter` → VEXEL DE!
  - `nix run .#install-vm -- --boot-disk` → bootet direkt die bereits installierte virtuelle NVMe (ohne ISO), um Post-Install, `vexel-greeter` & `vexel-store`-Updates zu testen.

---

## 10. Umsetzungs-Meilensteine

| Meilenstein | Inhalt | Akzeptanzkriterium |
|---|---|---|
| **M0 — Repo-Bootstrap & `vexel-wm --greeter`** | Neues Repo `vexel-os` mit `flake.nix` + Cargo-Workspace; minimales `--greeter`-Flag in `vexel-de` (`vexel-wm`) | `nix flake check` & `cargo check` in `vexel-os` grün |
| **M1 — `nixosModules.vexel-os` + `disko`-Templates** | Base-Modul, Branding (`VEXEL OS`), Hardware-Optionen, Profile (`desktop`/`dev`/`gaming`), 4 `disko`-Templates (Btrfs/ext4 × plain/LUKS2) | Test-System evaluiert & baut sauber via `nix build` |
| **M2 — `vexel-greeter` (`greetd`)** | Multi-Monitor-Greeter in `vexel-ui` + `greetd`-IPC + `logind`-Power-Aktionen | VM bootet in `vexel-greeter`, Login entsperrt Keyring & startet VEXEL DE |
| **M3 — Live-ISO (inkl. Offline-Closure) & `install-vm`** | `iso/default.nix` + `base-closure.nix` + QEMU/OVMF `apps.install-vm` | ISO bootet in QEMU (UEFI), manueller Offline-`nixos-install` klappt ohne Netzwerk |
| **M4 — `vexel-install` Backend (Probe, Generator, Runner)** | Disk-/GPU-/Netzwerk-Erkennung, Template-Generator + Unit-Tests, Streaming-Runner für `disko` & `nixos-install` | Alle Generator-/Parser-Tests grün; CLI-Dry-Run erzeugt valide Flake |
| **M5 — `vexel-install` GUI-Wizard (`vexel-ui`)** | Kompletter 6-Schritt-Wizard inkl. Live-Tastaturwechsel, Disk-Schutz, LUKS2-Maske, Config-Preview & Live-Log | End-to-End-Installation in `install-vm` (Btrfs + LUKS2 & Offline) bis Reboot in `vexel-greeter` |
| **M6 — Bare-Metal-Feinschliff & Doku** | Plymouth-Splash, Live-ISO Welcome-Prompt, Bare-Metal-Test (ThinkPad / Desktop), `README.md` & `INSTALL.md` | Echte Bare-Metal-Installation per USB-Stick erfolgreich |

---

## Bestätigte Rahmenbedingungen
- **Lokale Repos:** `~/Code/vexel/vexel-de` und `~/Code/vexel/vexel-os`
- **Upstream-URLs:** `github:mlsen/vexel-de` und `github:mlsen/vexel-os`
- **Nächster Schritt (M0):** `--greeter`-Modus in `vexel-wm` (`vexel-de`) ergänzen + Repo `vexel-os` unter `~/Code/vexel/vexel-os` initialisieren.
