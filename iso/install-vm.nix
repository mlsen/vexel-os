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
  --memory <MB>        RAM size in MiB (default: 4096)
  --cores <N>          vCPU cores (default: 4)
  --disk-size <SIZE>   Virtual NVMe disk size (default: 32G)
  --state-dir <DIR>    Directory storing nvme.qcow2 and OVMF_VARS.fd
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

  if [ "$KEEP_DISK" -eq 0 ] || [ ! -f "$DISK_IMG" ]; then
    echo "Creating fresh $DISK_SIZE virtual NVMe disk at $DISK_IMG..."
    rm -f "$DISK_IMG" "$VARS_IMG"
    ${pkgs.qemu}/bin/qemu-img create -f qcow2 "$DISK_IMG" "$DISK_SIZE" >/dev/null
  fi

  if [ ! -f "$VARS_IMG" ]; then
    cp "${ovmfVars}" "$VARS_IMG"
    chmod 644 "$VARS_IMG"
  fi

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

  QEMU_ARGS=(
    -machine q35,accel=kvm:tcg
    -cpu host
    -smp "$CORES"
    -m "$MEMORY_MB"
    -drive "if=pflash,format=raw,readonly=on,file=${ovmfCode}"
    -drive "if=pflash,format=raw,file=$VARS_IMG"
    -drive "file=$DISK_IMG,if=none,id=nvme0,format=qcow2,discard=unmap"
    -device "nvme,id=nvme-ctrl0,serial=VEXELNVME0"
    -device "nvme-ns,drive=nvme0,bus=nvme-ctrl0,bootindex=1"
    -device virtio-tablet-pci
    -serial "file:$STATE_DIR/serial.log"
  )

  if [ "$HEADLESS" -eq 1 ]; then
    QEMU_ARGS+=(
      -audiodev none,id=snd0
      -device ich9-intel-hda
      -device hda-output,audiodev=snd0
      -vga none
      -device "virtio-vga,xres=1920,yres=1080"
      -display none
    )
  elif [ "$USE_GL" -eq 1 ]; then
    QEMU_ARGS+=(
      -audiodev pa,id=snd0
      -device ich9-intel-hda
      -device hda-output,audiodev=snd0
      -vga none
      -device "virtio-vga-gl,xres=1920,yres=1080"
      -display "sdl,gl=on,show-cursor=off"
    )
  else
    QEMU_ARGS+=(
      -audiodev pa,id=snd0
      -device ich9-intel-hda
      -device hda-output,audiodev=snd0
      -vga none
      -device "virtio-vga,xres=1920,yres=1080"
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

  exec ${pkgs.qemu}/bin/qemu-system-x86_64 "''${QEMU_ARGS[@]}" "''${EXTRA_QEMU_ARGS[@]}"
''
