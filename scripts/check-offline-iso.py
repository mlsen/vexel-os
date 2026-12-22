#!/usr/bin/env python3
"""Checks that every installation the offline medium promises can be built without internet.

    nix develop --command python3 scripts/check-offline-iso.py [--profiles]

Generates configurations the way the installer does, and walks the derivation graph of each
one: an output is available if it is on the medium or can be built there from available
inputs. Anything that would have to be downloaded is reported, together with what needs it.
Only evaluates; nothing is installed. The medium's store content is built if necessary.
"""
import argparse
import concurrent.futures
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile

REPO = pathlib.Path(__file__).resolve().parent.parent
STORE = "/nix/store/"


def run(*cmd):
    done = subprocess.run(cmd, capture_output=True, text=True, cwd=REPO)
    if done.returncode:
        sys.exit(f"{' '.join(cmd[:4])} …\n{done.stderr[-3000:]}")
    return done.stdout


def medium_paths(config):
    iso = f'(builtins.getFlake "git+file://{REPO}").nixosConfigurations.{config}'
    info = run("nix", "build", "--impure", "--no-link", "--print-out-paths", "--expr",
               f"{iso}.pkgs.closureInfo {{ rootPaths = {iso}.config.isoImage.storeContents; }}")
    return set(pathlib.Path(info.strip(), "store-paths").read_text().split())


# name -> (CLI arguments of the dry run, [(text in configuration.nix, replacement)])
LUKS = ["--encrypt"]
TPM2 = ('snapshots.enable = true;', 'snapshots.enable = true;\n    security.tpm2.enable = true;')
VARIANTS = {
    "btrfs": ([], []),
    "sata disk": (["--disk", "/dev/sda"], []),
    "luks": (LUKS, []),
    "luks + tpm2": (LUKS, [TPM2]),
    "ext4": (["--fs", "ext4"], []),
    "ext4 + luks": (["--fs", "ext4", *LUKS], []),
    "laptop + fingerprint": ([], [("laptop = false;", "laptop = true;\n      fingerprint = true;")]),
    "laptop, no reader": ([], [("laptop = false;", "laptop = true;")]),
    "no snapshots": ([], [("snapshots.enable = true;", "")]),
    "auto-login": ([], [("autoLoginUser = null;", 'autoLoginUser = "user";')]),
    "hibernation": ([], [("snapshots.enable = true;",
                          "hibernation = { enable = true; swapSizeMb = 8192; };")]),
    "dual boot": ([], [("\n    ./disko.nix", "")]),
    "amd": ([], [('gpu = "auto";', 'gpu = "amd";')]),
    "intel": ([], [('gpu = "auto";', 'gpu = "intel";')]),
    "english": (["--theme", "catppuccin-latte"], [
        ('"de_DE.UTF-8"', '"en_US.UTF-8"'), ('"Europe/Berlin"', '"America/New_York"')]),
    "french keyboard": ([], [('layout = "us,de"', 'layout = "fr,us"'),
                             ('variant = "altgr-intl,"', 'variant = ","')]),
}
DUAL_BOOT_FS = """
  fileSystems."/" = { device = "/dev/disk/by-uuid/1b2c"; fsType = "btrfs"; options = [ "subvol=@" ]; };
  fileSystems."/boot" = { device = "/dev/disk/by-uuid/3D4E"; fsType = "vfat"; };
}
"""


def hardware_profiles():
    """Every nixos-hardware profile the installer may pick, except those that load the
    NVIDIA driver, which it refuses offline."""
    source = (REPO / "crates/vexel-install/src/probe.rs").read_text().split("mod tests")[0]
    matcher = source[source.index("pub fn match_nixos_hardware_profile"):]
    names = set(re.findall(r'"((?:[a-z0-9]+-)+[a-z0-9]+|framework)"', matcher))
    known = set(json.loads(run("nix", "eval", "--json", ".#nixosConfigurations.vexel-os-test", "--apply",
                               f'_: builtins.attrNames (builtins.getFlake "git+file://{REPO}").inputs.nixos-hardware.nixosModules',
                               "--impure")))
    return sorted(n for n in names & known if "nvidia" not in n)


# What nixos-generate-config finds on real machines, unlike in the base closure.
HARDWARE = """{ lib, modulesPath, ... }: {
  imports = [ (modulesPath + "/installer/scan/not-detected.nix") ];
  boot.initrd.availableKernelModules =
    [ "nvme" "xhci_pci" "thunderbolt" "usbhid" "usb_storage" "sd_mod" "rtsx_pci_sdmmc" ];
  boot.kernelModules = [ "kvm-%s" ];
  hardware.cpu.%s.updateMicrocode = lib.mkDefault true;
  nixpkgs.hostPlatform = "x86_64-linux";
}
"""


def generate(root, item):
    index, (name, (args, edits)) = item
    target = root / f"v{index}"
    run("target/debug/vexel-install", "--dry-run-dir", str(target),
        *([] if "--disk" in args else ["--disk", "/dev/nvme0n1"]), *args)
    config = target / "configuration.nix"
    text = config.read_text()
    text = re.sub(r"laptop = \w+;(\s*(fingerprint|nixosHardwareProfile) = [^;]+;)*", "laptop = false;", text)
    text = re.sub(r'gpu = "\w+";(\s*prime = \{.*?\};)?', 'gpu = "auto";', text, flags=re.S)
    for old, new in edits:
        if old not in text:
            sys.exit(f"{name}: the installer no longer writes {old!r}")
        text = text.replace(old, new)
    config.write_text(text)
    hardware = HARDWARE % (("amd",) * 2 if index % 2 else ("intel",) * 2)
    if name == "dual boot":
        hardware = hardware.rstrip().removesuffix("}") + DUAL_BOOT_FS
    (target / "hardware-configuration.nix").write_text(hardware)
    host = re.search(r'nixosConfigurations\."?([\w-]+)', (target / "flake.nix").read_text())[1]
    base = f"path:{target}#nixosConfigurations.{host}.config.system.build"
    opts = ["--override-input", "vexel-os", f"git+file://{REPO}", "--no-write-lock-file"]
    return name, [run("nix", "eval", "--raw", *opts, f"{base}.{attr}.drvPath")
                  for attr in ("toplevel", "destroyFormatMount")
                  if name != "dual boot" or attr == "toplevel"]


def main():
    cli = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    cli.add_argument("--iso", default="vexel-iso", help="ISO configuration to check")
    cli.add_argument("--only", help="check only variants whose name contains this")
    cli.add_argument("--have", help="file with the medium's store paths instead of --iso")
    cli.add_argument("--profiles", action="store_true",
                     help="also check every hardware profile the installer can pick")
    cli.add_argument("--jobs", type=int, default=4)
    opts = cli.parse_args()

    if opts.profiles:
        VARIANTS.update({f"profile {p}": ([], [
            ("laptop = false;", f'laptop = true;\n      nixosHardwareProfile = "{p}";')])
            for p in hardware_profiles()})
    variants = {n: v for n, v in VARIANTS.items() if not opts.only or opts.only in n}
    run("cargo", "build", "-q", "-p", "vexel-install")
    with tempfile.TemporaryDirectory() as tmp, \
            concurrent.futures.ThreadPoolExecutor(opts.jobs) as pool:
        medium = pool.submit(
            lambda: set(open(opts.have).read().split()) if opts.have else medium_paths(opts.iso))
        tops = dict(pool.map(lambda i: generate(pathlib.Path(tmp), i), enumerate(variants.items())))
        have = medium.result()
        shown = json.loads(run("nix", "derivation", "show", "-r", *sum(tops.values(), [])))

    full = lambda path: path if path.startswith(STORE) else STORE + path
    graph = {full(k): v for k, v in shown.get("derivations", shown).items()}
    sys.setrecursionlimit(100000)
    known = {}

    def output(drv, name):
        path = graph[drv]["outputs"][name].get("path")
        return path and full(path)

    def inputs(drv):
        node = graph[drv]
        drvs = node.get("inputs", {}).get("drvs") or node.get("inputDrvs") or {}
        return [(full(k), n) for k, v in drvs.items() for n in v["outputs"]]

    def sources(drv):
        node = graph[drv]
        return [full(s) for s in node.get("inputs", {}).get("srcs") or node.get("inputSrcs") or []]

    def available(drv, name):
        return output(drv, name) in have or buildable(drv)

    def buildable(drv):
        if drv not in known:
            fixed = any("hash" in o for o in graph[drv]["outputs"].values())
            # Sources are copied out of the flake inputs during evaluation: always there.
            known[drv] = not fixed and all(available(d, n) for d, n in inputs(drv))
        return known[drv]

    def missing(drv, seen, found):
        """The packages to blame: descends through what is assembled on the target."""
        for dep, name in inputs(drv):
            if available(dep, name) or (dep, name) in seen:
                continue
            seen.add((dep, name))
            env = graph[dep].get("env", {})
            env = env | json.loads(env.get("__json", "{}")) | graph[dep].get("structuredAttrs", {})
            if env.get("src") or env.get("srcs") or env.get("outputHash"):
                found[output(dep, name) or dep] = drv
            else:
                missing(dep, seen, found)

    failed = False
    for name, drvs in tops.items():
        found = {}
        for drv in drvs:
            if not buildable(drv):
                missing(drv, set(), found)
        print(f"{'FAIL' if found else 'ok  '}  {name}")
        for path, user in sorted(found.items(), key=lambda i: i[0][44:]):
            print(f"        {path[44:]}  (for {user[44:-4]})")
        failed |= bool(found) or not all(map(buildable, drvs))
    sys.exit(failed)


if __name__ == "__main__":
    os.environ["CARGO_TERM_QUIET"] = "true"
    main()
