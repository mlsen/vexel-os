{ pkgs, isoPackage }:
let
  ovmfCode = "${pkgs.OVMF.fd}/FV/OVMF_CODE.fd";
  ovmfVars = "${pkgs.OVMF.fd}/FV/OVMF_VARS.fd";
in
pkgs.writeShellScript "vexel-install-vm" ''
  set -euo pipefail

  STATE_DIR="''${VEXEL_VM_DIR:-''${XDG_CACHE_HOME:-$HOME/.cache}/vexel-os/install-vm}"
  DISK_SIZE="32G"
  MEMORY_MB="4096"
  CORES="4"
  BOOT_DISK=0
  KEEP_DISK=0
  USE_GL=1
  OFFLINE=0
  HEADLESS=0
  SSH_PORT="2222"
  VM_RES=""
  HOST_DPI=""
  QMP_SOCK=""
  EXTRA_QEMU_ARGS=()

  while [ "$#" -gt 0 ]; do
    case "$1" in
      --boot-disk)
        BOOT_DISK=1
        KEEP_DISK=1
        ;;
      --keep-disk)
        KEEP_DISK=1
        ;;
      --no-gl)
        USE_GL=0
        ;;
      --headless)
        HEADLESS=1
        USE_GL=0
        ;;
      --ssh-port)
        SSH_PORT="$2"
        shift
        ;;
      --resolution)
        VM_RES="$2"
        shift
        ;;
      --dpi)
        HOST_DPI="$2"
        shift
        ;;
      --offline)
        OFFLINE=1
        ;;
      --memory)
        MEMORY_MB="$2"
        shift
        ;;
      --cores)
        CORES="$2"
        shift
        ;;
      --disk-size)
        DISK_SIZE="$2"
        shift
        ;;
      --state-dir)
        STATE_DIR="$2"
        shift
        ;;
      --qmp-socket)
        QMP_SOCK="$2"
        shift
        ;;
      -h|--help)
        cat <<'HELP'
Usage: nix run .#install-vm -- [OPTIONS] [-- EXTRA_QEMU_ARGS...]

Launch a UEFI (OVMF) QEMU/KVM test machine with a 32 GiB virtual NVMe drive
for end-to-end VEXEL OS installation and post-install testing.

Options:
  --boot-disk          Boot directly from the installed virtual NVMe (no Live-ISO)
  --keep-disk          Keep the existing virtual NVMe & EFI vars instead of creating fresh ones
  --offline            Disable virtual NIC to verify 100% offline installation
  --no-gl              Use standard virtio-vga without VirGL host 3D acceleration
  --resolution <WxH>   Initial virtual display resolution (auto-detected from host monitor)
  --dpi <DPI>          Host DPI hint passed to guest via SMBIOS (auto-detected from host)
  --memory <MB>        RAM size in MiB (default: 4096)
  --cores <N>          vCPU cores (default: 4)
  --disk-size <SIZE>   Virtual NVMe disk size (default: 32G)
  --state-dir <DIR>    Directory storing nvme.qcow2 and OVMF_VARS.fd
  --qmp-socket <PATH>  QMP Unix socket path for automated debugging (default: <state-dir>/qmp.sock)
HELP
        exit 0
        ;;
      --)
        shift
        EXTRA_QEMU_ARGS+=("$@")
        break
        ;;
      *)
        EXTRA_QEMU_ARGS+=("$1")
        ;;
    esac
    shift
  done

  mkdir -p "$STATE_DIR"
  DISK_IMG="$STATE_DIR/nvme.qcow2"
  VARS_IMG="$STATE_DIR/OVMF_VARS.fd"
  QMP_SOCK="''${QMP_SOCK:-''${VEXEL_VM_QMP_SOCKET:-$STATE_DIR/qmp.sock}}"
  rm -f "$QMP_SOCK"

  if [ "$KEEP_DISK" -eq 0 ] || [ ! -f "$DISK_IMG" ]; then
    echo "Creating fresh $DISK_SIZE virtual NVMe disk at $DISK_IMG..."
    rm -f "$DISK_IMG" "$VARS_IMG"
    ${pkgs.qemu}/bin/qemu-img create -f qcow2 "$DISK_IMG" "$DISK_SIZE" >/dev/null
  fi

  if [ ! -f "$VARS_IMG" ]; then
    cp "${ovmfVars}" "$VARS_IMG"
    chmod 644 "$VARS_IMG"
  fi

  # Auto-detect host display resolution & DPI so the VM starts at crisp HiDPI proportions
  HOST_W=0
  PHYS_DPI=0
  XFT_DPI=0

  if [ "$HEADLESS" -eq 0 ]; then
    # 1. True physical panel mode & EDID dimensions from kernel DRM sysfs
    #    (immune to X11/Cinnamon fractional-scaling virtual framebuffers & Xft.dpi quirks; works on X11 & Wayland)
    for status_file in /sys/class/drm/card*-*/status; do
      [ -r "$status_file" ] || continue
      [ "$(cat "$status_file" 2>/dev/null || true)" = "connected" ] || continue
      conn_dir="$(dirname "$status_file")"
      mode_line="$(head -n 1 "$conn_dir/modes" 2>/dev/null || true)"
      drm_w="''${mode_line%%x*}"
      case "$drm_w" in
        ""|*[!0-9]*) continue ;;
      esac
      if [ "$drm_w" -gt "$HOST_W" ]; then
        HOST_W="$drm_w"
      fi
      # Mixed setups (e.g. 27" 1440p next to a 28" 4K): the first connector in glob order
      # is arbitrary, so the HiDPI panel wins. Override with --dpi if needed.
      if [ -r "$conn_dir/edid" ]; then
        edid_w_cm="$(od -An -tu1 -j21 -N1 "$conn_dir/edid" 2>/dev/null | tr -d '[:space:]' || true)"
        case "$edid_w_cm" in
          ""|*[!0-9]*) ;;
          *)
            if [ "$edid_w_cm" -ge 18 ]; then
              conn_dpi="$(( (drm_w * 254 + edid_w_cm * 50) / (edid_w_cm * 100) ))"
              if [ "$conn_dpi" -gt "$PHYS_DPI" ]; then
                PHYS_DPI="$conn_dpi"
              fi
            fi
            ;;
        esac
      fi
    done

    # 2. X11 xrandr fallback if DRM sysfs was unavailable
    if [ "$HOST_W" -eq 0 ] || [ "$PHYS_DPI" -eq 0 ]; then
      if [ -n "''${DISPLAY:-}" ] && command -v xrandr >/dev/null 2>&1; then
        XR_LINE="$(xrandr --query 2>/dev/null | awk '/ connected primary / { print; exit }' || true)"
        if [ -z "$XR_LINE" ]; then
          XR_LINE="$(xrandr --query 2>/dev/null | awk '/ connected [0-9]+x[0-9]+/ { print; exit }' || true)"
        fi
        if [ -n "$XR_LINE" ]; then
          XR_W="$(echo "$XR_LINE" | sed -nE 's/.* ([0-9]+)x[0-9]+\+[0-9]+\+[0-9]+.*/\1/p' || true)"
          XR_MM="$(echo "$XR_LINE" | sed -nE 's/.* ([0-9]+)mm x [0-9]+mm.*/\1/p' || true)"
          if [ "$HOST_W" -eq 0 ] && [ -n "$XR_W" ] && [ "$XR_W" -gt 0 ]; then
            HOST_W="$XR_W"
          fi
          if [ "$PHYS_DPI" -eq 0 ] && [ -n "$XR_W" ] && [ -n "$XR_MM" ] && [ "$XR_MM" -ge 180 ]; then
            PHYS_DPI="$(( (XR_W * 254 + XR_MM * 5) / (XR_MM * 10) ))"
          fi
        fi
      fi
    fi

    # 3. Xft.dpi fallback only if no physical EDID DPI could be read
    if [ "$PHYS_DPI" -eq 0 ] && [ -n "''${DISPLAY:-}" ] && command -v xrdb >/dev/null 2>&1; then
      XFT_RAW="$(xrdb -query 2>/dev/null | awk -F: '/^Xft\.dpi:/ { gsub(/[ \t]/, "", $2); print int($2 + 0.5); exit }' || true)"
      case "$XFT_RAW" in
        ""|*[!0-9]*) ;;
        *)
          if [ "$XFT_RAW" -ge 72 ] && [ "$XFT_RAW" -le 384 ]; then
            XFT_DPI="$XFT_RAW"
          fi
          ;;
      esac
    fi

    if [ -z "$HOST_DPI" ]; then
      if [ "$PHYS_DPI" -ge 72 ] && [ "$PHYS_DPI" -le 384 ]; then
        HOST_DPI="$PHYS_DPI"
      elif [ "$XFT_DPI" -ge 72 ] && [ "$XFT_DPI" -le 384 ]; then
        HOST_DPI="$XFT_DPI"
      fi
    fi

    if [ -z "$VM_RES" ]; then
      if [ "$HOST_W" -ge 3200 ]; then
        VM_RES="2560x1440"
      elif [ "$HOST_W" -ge 2400 ]; then
        VM_RES="1920x1080"
      elif [ "$HOST_W" -gt 0 ]; then
        VM_RES="1600x900"
      else
        VM_RES="1920x1080"
      fi
    fi
  else
    VM_RES="''${VM_RES:-1920x1080}"
  fi

  VM_XRES="''${VM_RES%%x*}"
  VM_YRES="''${VM_RES#*x}"

  # Prevent HiDPI host GTK from double-scaling the QEMU framebuffer
  export GDK_SCALE=1
  export GDK_DPI_SCALE=1

  # Ensure Mesa/GBM/VirGL drivers work on non-NixOS hosts too
  if [ ! -d /run/opengl-driver/lib/gbm ]; then
    export GBM_BACKENDS_PATH="''${GBM_BACKENDS_PATH:-${pkgs.mesa}/lib/gbm}"
    export LIBGL_DRIVERS_PATH="''${LIBGL_DRIVERS_PATH:-${pkgs.mesa}/lib/dri}"
    export __EGL_VENDOR_LIBRARY_DIRS="''${__EGL_VENDOR_LIBRARY_DIRS:-${pkgs.mesa}/share/glvnd/egl_vendor.d}"
    export LD_LIBRARY_PATH="${pkgs.mesa}/lib''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  fi

  if [ -r /dev/kvm ]; then
    QEMU_CPU="host"
  else
    QEMU_CPU="max"
  fi

  QEMU_ARGS=(
    -machine q35,accel=kvm:tcg
    -cpu "$QEMU_CPU"
    -smp "$CORES"
    -m "$MEMORY_MB"
    -drive "if=pflash,format=raw,readonly=on,file=${ovmfCode}"
    -drive "if=pflash,format=raw,file=$VARS_IMG"
    -drive "file=$DISK_IMG,if=none,id=nvme0,format=qcow2,discard=unmap"
    -device "nvme,id=nvme-ctrl0,serial=VEXELNVME0"
    -device "nvme-ns,drive=nvme0,bus=nvme-ctrl0,bootindex=1"
    -device virtio-tablet-pci
    -serial "file:$STATE_DIR/serial.log"
    -qmp "unix:$QMP_SOCK,server=on,wait=off"
  )

  if [ -n "$HOST_DPI" ]; then
    QEMU_ARGS+=(-smbios "type=1,sku=vexel-dpi:$HOST_DPI")
    echo "Host display: ''${HOST_W}px (DPI ''${HOST_DPI}) -> VM ''${VM_XRES}x''${VM_YRES}"
  fi

  if [ "$HEADLESS" -eq 1 ]; then
    QEMU_ARGS+=(
      -audiodev none,id=snd0
      -device ich9-intel-hda
      -device hda-output,audiodev=snd0
      -vga none
      -device "virtio-vga,xres=$VM_XRES,yres=$VM_YRES"
      -display none
    )
  elif [ "$USE_GL" -eq 1 ]; then
    QEMU_ARGS+=(
      -audiodev pa,id=snd0
      -device ich9-intel-hda
      -device hda-output,audiodev=snd0
      -vga none
      -device "virtio-vga-gl,xres=$VM_XRES,yres=$VM_YRES"
      -display "sdl,gl=on,show-cursor=off"
    )
  else
    QEMU_ARGS+=(
      -audiodev pa,id=snd0
      -device ich9-intel-hda
      -device hda-output,audiodev=snd0
      -vga none
      -device "virtio-vga,xres=$VM_XRES,yres=$VM_YRES"
      -display "sdl,show-cursor=off"
    )
  fi

  if [ "$OFFLINE" -eq 1 ]; then
    QEMU_ARGS+=(-nic none)
  else
    QEMU_ARGS+=(-nic "user,model=virtio-net-pci,hostfwd=tcp:127.0.0.1:$SSH_PORT-:22")
  fi

  if [ "$BOOT_DISK" -eq 0 ]; then
    ISO_FILE="$(find "${isoPackage}/iso" -maxdepth 1 -name '*.iso' | head -n 1)"
    if [ -z "$ISO_FILE" ]; then
      echo "Error: no ISO image found in ${isoPackage}/iso" >&2
      exit 1
    fi
    echo "Booting VEXEL OS Live-ISO ($ISO_FILE) + NVMe ($DISK_IMG)..."
    QEMU_ARGS+=(
      -drive "file=$ISO_FILE,media=cdrom,readonly=on,if=none,id=cd0"
      -device "ide-cd,drive=cd0,bootindex=2"
    )
  else
    echo "Booting installed VEXEL OS disk ($DISK_IMG) via UEFI..."
  fi

  echo "Debug bridge: QMP=$QMP_SOCK  Serial=$STATE_DIR/serial.log"
  exec ${pkgs.qemu}/bin/qemu-system-x86_64 "''${QEMU_ARGS[@]}" "''${EXTRA_QEMU_ARGS[@]}"
''
