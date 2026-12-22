use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

pub const DEFAULT_OFFLINE_INPUTS_DIR: &str = "/etc/vexel-os/offline-inputs";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuVendor {
    Auto,
    Amd,
    Intel,
    Nvidia,
}

impl GpuVendor {
    pub fn as_nix_str(self) -> &'static str {
        match self {
            GpuVendor::Auto => "auto",
            GpuVendor::Amd => "amd",
            GpuVendor::Intel => "intel",
            GpuVendor::Nvidia => "nvidia",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            GpuVendor::Auto => "Auto (Generic / Mesa)",
            GpuVendor::Amd => "AMD Radeon (amdgpu)",
            GpuVendor::Intel => "Intel Graphics (i915 / Xe)",
            GpuVendor::Nvidia => "NVIDIA (proprietary + KMS)",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartitionInfo {
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub fstype: Option<String>,
    pub label: Option<String>,
    pub mountpoints: Vec<String>,
    /// GPT partition type GUID (lowercase) or MBR type (e.g. `0xef`), if known.
    pub parttype: Option<String>,
    /// `true` for device-mapper children (e.g. an opened LUKS volume), never installable.
    pub is_mapper: bool,
}

/// What tells one disk from another independently of its `/dev` name, which the
/// kernel hands out in detection order (a USB disk plugged in later can take over
/// `/dev/sdb`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskIdentity {
    pub size_bytes: u64,
    pub model: String,
    pub serial: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    pub name: String,
    pub path: String,
    pub model: String,
    pub serial: String,
    pub size_bytes: u64,
    pub transport: String,
    pub removable: bool,
    pub is_boot_medium: bool,
    pub partitions: Vec<PartitionInfo>,
}

impl DiskInfo {
    pub fn identity(&self) -> DiskIdentity {
        DiskIdentity {
            size_bytes: self.size_bytes,
            model: self.model.clone(),
            serial: self.serial.clone(),
        }
    }

    pub fn display_title(&self) -> String {
        if self.model.is_empty() {
            self.path.clone()
        } else {
            format!("{} ({})", self.model, self.path)
        }
    }

    pub fn transport_badge(&self) -> String {
        if self.transport.is_empty() {
            if self.name.starts_with("nvme") {
                "NVMe".into()
            } else if self.name.starts_with("vd") {
                "VirtIO".into()
            } else {
                "DISK".into()
            }
        } else {
            self.transport.to_ascii_uppercase()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WifiNetwork {
    pub ssid: String,
    pub signal: u8,
    pub secured: bool,
    pub active: bool,
    /// nmcli SECURITY field, e.g. `WPA2`, `WPA2 WPA3`, `WPA3`, `802.1X`.
    pub security: String,
}

#[derive(Debug, Clone)]
pub struct SystemProbe {
    pub is_uefi: bool,
    pub is_laptop: bool,
    pub on_ac_power: bool,
    pub battery_percent: Option<u8>,
    pub network_online: bool,
    pub offline_ready: bool,
    pub offline_inputs_dir: PathBuf,
    pub gpu_vendor: GpuVendor,
    pub gpu_description: String,
    pub memory_gib: f32,
    pub cpu_model: String,
    pub dmi_model: String,
    pub detected_hw_profile: Option<String>,
    /// Only exact matches are applied automatically.
    pub detected_hw_profile_exact: bool,
    pub has_tpm2: bool,
    pub has_fingerprint: bool,
    pub wifi_networks: Vec<WifiNetwork>,
    pub disks: Vec<DiskInfo>,
}

impl SystemProbe {
    pub fn detect() -> Self {
        let is_uefi = Path::new("/sys/firmware/efi").is_dir();
        let (is_laptop, on_ac_power, battery_percent) = detect_power_and_laptop();
        let network_online = detect_network_online();
        let offline_inputs_dir = std::env::var_os("VEXEL_OFFLINE_INPUTS_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_OFFLINE_INPUTS_DIR));
        let offline_ready = offline_inputs_dir.join("nixpkgs").exists()
            && offline_inputs_dir.join("vexel-os").exists();
        let (gpu_vendor, gpu_description) = detect_gpu();
        let memory_gib = detect_memory_gib();
        let cpu_model = detect_cpu_model();
        let (dmi_model, hw_match) = detect_dmi_and_hw_profile(gpu_vendor);
        let detected_hw_profile = hw_match.map(|m| m.attr.to_string());
        let detected_hw_profile_exact = hw_match.is_some_and(|m| m.exact);
        let has_tpm2 = Path::new("/dev/tpmrm0").exists() || Path::new("/dev/tpm0").exists();
        let has_fingerprint = detect_fingerprint_reader();
        // Scanned asynchronously by the UI (nmcli can take seconds).
        let wifi_networks = Vec::new();
        let disks = detect_disks().unwrap_or_default();

        Self {
            is_uefi,
            is_laptop,
            on_ac_power,
            battery_percent,
            network_online,
            offline_ready,
            offline_inputs_dir,
            gpu_vendor,
            gpu_description,
            memory_gib,
            cpu_model,
            dmi_model,
            detected_hw_profile,
            detected_hw_profile_exact,
            has_tpm2,
            has_fingerprint,
            wifi_networks,
            disks,
        }
    }

    pub fn first_installable_disk(&self) -> Option<&DiskInfo> {
        self.disks.iter().find(|d| !d.is_boot_medium)
    }
}

#[derive(Debug, Deserialize)]
struct LsblkRoot {
    #[serde(default)]
    blockdevices: Vec<LsblkDevice>,
}

#[derive(Debug, Deserialize)]
struct LsblkDevice {
    name: String,
    path: Option<String>,
    #[serde(default)]
    size: Option<serde_json::Value>,
    model: Option<String>,
    #[serde(default)]
    serial: Option<String>,
    tran: Option<String>,
    #[serde(default)]
    rm: Option<serde_json::Value>,
    #[serde(default)]
    ro: Option<serde_json::Value>,
    #[serde(rename = "type")]
    dev_type: Option<String>,
    fstype: Option<String>,
    label: Option<String>,
    #[serde(default)]
    parttype: Option<String>,
    #[serde(default)]
    mountpoints: Vec<Option<String>>,
    #[serde(default)]
    mountpoint: Option<String>,
    #[serde(default)]
    children: Vec<LsblkDevice>,
}

fn parse_u64_val(val: Option<&serde_json::Value>) -> u64 {
    match val {
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(serde_json::Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn parse_bool_val(val: Option<&serde_json::Value>) -> bool {
    match val {
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0) != 0,
        Some(serde_json::Value::String(s)) => matches!(s.trim(), "1" | "true" | "TRUE"),
        _ => false,
    }
}

fn collect_mountpoints(dev: &LsblkDevice) -> Vec<String> {
    let mut out = Vec::new();
    for s in dev.mountpoints.iter().flatten() {
        if !s.trim().is_empty() {
            out.push(s.trim().to_string());
        }
    }
    if let Some(ref mp) = dev.mountpoint {
        let s = mp.trim();
        if !s.is_empty() && !out.iter().any(|x| x == s) {
            out.push(s.to_string());
        }
    }
    out
}

fn is_protected_mountpoint(mp: &str) -> bool {
    matches!(
        mp,
        "/" | "/boot"
            | "/boot/efi"
            | "/nix"
            | "/nix/store"
            | "/nix/.ro-store"
            | "/nix/.rw-store"
            | "/iso"
            | "/run/initramfs/live"
    ) || mp.starts_with("/iso/")
        || mp.starts_with("/nix/.")
}

fn device_tree_has_protected_mount(dev: &LsblkDevice) -> bool {
    if collect_mountpoints(dev)
        .iter()
        .any(|m| is_protected_mountpoint(m))
    {
        return true;
    }
    dev.children.iter().any(device_tree_has_protected_mount)
}

fn flatten_partitions(children: &[LsblkDevice], out: &mut Vec<PartitionInfo>) {
    for child in children {
        let dtype = child.dev_type.as_deref().unwrap_or("");
        if dtype == "part" || dtype == "crypt" {
            let path = child
                .path
                .clone()
                .unwrap_or_else(|| format!("/dev/{}", child.name));
            out.push(PartitionInfo {
                name: child.name.clone(),
                path,
                size_bytes: parse_u64_val(child.size.as_ref()),
                fstype: child.fstype.clone().filter(|s| !s.trim().is_empty()),
                label: child.label.clone().filter(|s| !s.trim().is_empty()),
                mountpoints: collect_mountpoints(child),
                parttype: child
                    .parttype
                    .as_deref()
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty()),
                is_mapper: dtype == "crypt",
            });
        }
        flatten_partitions(&child.children, out);
    }
}

pub fn parse_lsblk_json(json: &str) -> Result<Vec<DiskInfo>, String> {
    let parsed: LsblkRoot =
        serde_json::from_str(json).map_err(|e| format!("lsblk JSON parse error: {e}"))?;
    let mut disks = Vec::new();

    for dev in parsed.blockdevices {
        let dtype = dev.dev_type.as_deref().unwrap_or("");
        if dtype != "disk" {
            continue;
        }
        if dev.name.starts_with("loop")
            || dev.name.starts_with("zram")
            || dev.name.starts_with("ram")
            || dev.name.starts_with("sr")
            || (dev.name.starts_with("mmcblk")
                && (dev.name.contains("boot") || dev.name.ends_with("rpmb")))
        {
            continue;
        }
        let size_bytes = parse_u64_val(dev.size.as_ref());
        let read_only = parse_bool_val(dev.ro.as_ref());
        if size_bytes == 0 || (read_only && size_bytes < 1024 * 1024 * 1024) {
            continue;
        }

        let path = dev
            .path
            .clone()
            .unwrap_or_else(|| format!("/dev/{}", dev.name));
        let model = dev.model.as_deref().unwrap_or("").trim().to_string();
        let serial = dev.serial.as_deref().unwrap_or("").trim().to_string();
        let transport = dev.tran.as_deref().unwrap_or("").trim().to_string();
        let removable = parse_bool_val(dev.rm.as_ref());
        let is_boot_medium = device_tree_has_protected_mount(&dev);
        let mut partitions = Vec::new();
        flatten_partitions(&dev.children, &mut partitions);

        disks.push(DiskInfo {
            name: dev.name,
            path,
            model,
            serial,
            size_bytes,
            transport,
            removable,
            is_boot_medium,
            partitions,
        });
    }

    // Sort installable internal drives first, protected boot media last
    disks.sort_by(|a, b| {
        a.is_boot_medium
            .cmp(&b.is_boot_medium)
            .then_with(|| a.removable.cmp(&b.removable))
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(disks)
}

pub fn detect_disks() -> Result<Vec<DiskInfo>, String> {
    let out = Command::new("lsblk")
        .args([
            "--json",
            "--bytes",
            "--output",
            "NAME,PATH,SIZE,MODEL,SERIAL,TRAN,RM,RO,TYPE,MOUNTPOINTS,FSTYPE,LABEL,PARTTYPE",
        ])
        .output()
        .map_err(|e| format!("failed to run lsblk: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "lsblk exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    parse_lsblk_json(&String::from_utf8_lossy(&out.stdout))
}

/// Last check before a whole disk is erased: `path` must still be the disk the user
/// confirmed (same size, model and serial number) and must not carry the running
/// system. `disks` is a fresh [`detect_disks`] result.
pub fn verify_target_disk(
    disks: &[DiskInfo],
    path: &str,
    expected: Option<&DiskIdentity>,
) -> Result<(), String> {
    let Some(disk) = disks.iter().find(|d| d.path == path) else {
        return Err(format!(
            "Refusing to erase {path}: the disk is no longer present."
        ));
    };
    if disk.is_boot_medium {
        return Err(format!(
            "Refusing to erase {path}: it holds the running system (boot medium)."
        ));
    }
    if let Some(want) = expected {
        let now = disk.identity();
        if now != *want {
            let describe = |id: &DiskIdentity| {
                format!(
                    "{} {}{}",
                    if id.model.is_empty() {
                        "disk"
                    } else {
                        id.model.as_str()
                    },
                    format_bytes(id.size_bytes),
                    if id.serial.is_empty() {
                        String::new()
                    } else {
                        format!(", serial {}", id.serial)
                    }
                )
            };
            return Err(format!(
                "Refusing to erase {path}: it is now a different disk ({}) than the one selected ({}). Re-scan and select the target again.",
                describe(&now),
                describe(want)
            ));
        }
    }
    Ok(())
}

/// GPT type GUID of an EFI System Partition.
pub const GPT_ESP: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";
const GPT_MS_RESERVED: &str = "e3c9e316-0b5c-4db8-817d-f92df00215ae";
const GPT_WIN_RECOVERY: &str = "de94bba4-06d1-4d40-a16a-bfd50179d6ac";
/// systemd-boot keeps every kernel + initrd generation on the ESP: the default
/// 100 MB Windows ESP fills up after the first rebuild.
pub const MIN_DUALBOOT_ESP_BYTES: u64 = 500 * 1024 * 1024;
pub const MIN_DUALBOOT_ROOT_BYTES: u64 = 20 * 1024 * 1024 * 1024;

/// Why a partition must not be used in dual-boot mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PartitionBlocker {
    Mounted,
    Mapper,
    Windows,
    BitLocker,
    Encrypted,
    SystemPartition,
    FatData,
    RaidOrLvm,
    NotEsp,
    TooSmall,
}

impl PartitionBlocker {
    pub fn label(self, de: bool) -> &'static str {
        match (self, de) {
            (Self::Mounted, true) => "eingehängt",
            (Self::Mounted, false) => "mounted",
            (Self::Mapper, true) => "geöffnetes Gerät",
            (Self::Mapper, false) => "mapped device",
            (Self::Windows, true) => "Windows (NTFS) – geschützt",
            (Self::Windows, false) => "Windows (NTFS) – protected",
            (Self::BitLocker, true) => "BitLocker – geschützt",
            (Self::BitLocker, false) => "BitLocker – protected",
            (Self::Encrypted, true) => "verschlüsselt (LUKS) – geschützt",
            (Self::Encrypted, false) => "encrypted (LUKS) – protected",
            (Self::SystemPartition, true) => "System-/Wiederherstellungspartition",
            (Self::SystemPartition, false) => "system/recovery partition",
            (Self::FatData, true) => "FAT/exFAT – geschützt",
            (Self::FatData, false) => "FAT/exFAT – protected",
            (Self::RaidOrLvm, true) => "RAID/LVM/ZFS-Mitglied",
            (Self::RaidOrLvm, false) => "RAID/LVM/ZFS member",
            (Self::NotEsp, true) => "keine EFI-Partition",
            (Self::NotEsp, false) => "not an EFI partition",
            (Self::TooSmall, true) => "zu klein",
            (Self::TooSmall, false) => "too small",
        }
    }
}

fn fstype_lower(p: &PartitionInfo) -> String {
    p.fstype
        .as_deref()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

/// A partition may only be formatted as the new root if it carries nothing that
/// looks like Windows, encrypted or otherwise in-use data.
pub fn root_partition_blocker(p: &PartitionInfo) -> Option<PartitionBlocker> {
    if p.is_mapper {
        return Some(PartitionBlocker::Mapper);
    }
    if !p.mountpoints.is_empty() {
        return Some(PartitionBlocker::Mounted);
    }
    let pt = p.parttype.as_deref().unwrap_or("");
    if pt == GPT_ESP
        || pt == GPT_MS_RESERVED
        || pt == GPT_WIN_RECOVERY
        || pt == "0xef"
        || pt == "0x27"
    {
        return Some(PartitionBlocker::SystemPartition);
    }
    match fstype_lower(p).as_str() {
        "ntfs" | "ntfs3" => return Some(PartitionBlocker::Windows),
        "bitlocker" => return Some(PartitionBlocker::BitLocker),
        "crypto_luks" => return Some(PartitionBlocker::Encrypted),
        "vfat" | "fat" | "fat16" | "fat32" | "msdos" | "exfat" => {
            return Some(PartitionBlocker::FatData)
        }
        "lvm2_member" | "linux_raid_member" | "zfs_member" | "bcache" => {
            return Some(PartitionBlocker::RaidOrLvm)
        }
        "swap" | "iso9660" | "udf" => return Some(PartitionBlocker::SystemPartition),
        _ => {}
    }
    if p.size_bytes < MIN_DUALBOOT_ROOT_BYTES {
        return Some(PartitionBlocker::TooSmall);
    }
    None
}

/// The ESP is kept (not formatted) but must really be an ESP and large enough
/// for systemd-boot's kernels.
pub fn esp_partition_blocker(p: &PartitionInfo) -> Option<PartitionBlocker> {
    if p.is_mapper {
        return Some(PartitionBlocker::Mapper);
    }
    if !p.mountpoints.is_empty() {
        return Some(PartitionBlocker::Mounted);
    }
    if !matches!(
        fstype_lower(p).as_str(),
        "vfat" | "fat" | "fat16" | "fat32" | "msdos"
    ) {
        return Some(PartitionBlocker::NotEsp);
    }
    match p.parttype.as_deref() {
        Some(pt) if pt != GPT_ESP && pt != "0xef" => return Some(PartitionBlocker::NotEsp),
        _ => {}
    }
    if p.size_bytes < MIN_DUALBOOT_ESP_BYTES {
        return Some(PartitionBlocker::TooSmall);
    }
    None
}

/// Fresh `lsblk` view of a single partition, used for the last-moment safety
/// check right before anything is formatted.
pub fn probe_partition(path: &str) -> Result<PartitionInfo, String> {
    let out = Command::new("lsblk")
        .args([
            "--json",
            "--bytes",
            "--output",
            "NAME,PATH,SIZE,TYPE,MOUNTPOINTS,FSTYPE,LABEL,PARTTYPE",
            path,
        ])
        .output()
        .map_err(|e| format!("failed to run lsblk: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "lsblk {path} exited with {}: {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    let parsed: LsblkRoot =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("lsblk JSON parse error: {e}"))?;
    let mut parts = Vec::new();
    flatten_partitions(&parsed.blockdevices, &mut parts);
    parts
        .into_iter()
        .find(|p| p.path == path)
        .ok_or_else(|| format!("{path} is not a partition"))
}

pub fn detect_gpu_from_lspci(output: &str) -> (GpuVendor, String) {
    let mut gpus: Vec<(GpuVendor, String)> = Vec::new();
    for line in output.lines() {
        let lower = line.to_ascii_lowercase();
        let is_gpu = lower.contains("vga compatible controller")
            || lower.contains("3d controller")
            || lower.contains("display controller");
        if !is_gpu {
            continue;
        }
        let desc = line
            .split_once(": ")
            .map(|(_, rest)| rest.trim().to_string())
            .unwrap_or_else(|| line.trim().to_string());
        let vendor = if lower.contains("[10de:") || lower.contains("nvidia") {
            GpuVendor::Nvidia
        } else if lower.contains("[1002:")
            || lower.contains("amd/ati")
            || lower.contains("advanced micro devices")
            || lower.contains("radeon")
        {
            GpuVendor::Amd
        } else if lower.contains("[8086:") || lower.contains("intel") {
            GpuVendor::Intel
        } else {
            GpuVendor::Auto
        };
        gpus.push((vendor, desc));
    }

    if gpus.is_empty() {
        return (GpuVendor::Auto, "Generic / Virtual GPU".into());
    }

    // Prefer discrete GPU vendor if present, otherwise first detected GPU
    let chosen_vendor = gpus
        .iter()
        .find(|(v, _)| *v == GpuVendor::Amd)
        .or_else(|| gpus.iter().find(|(v, _)| *v == GpuVendor::Nvidia))
        .or_else(|| gpus.iter().find(|(v, _)| *v == GpuVendor::Intel))
        .map(|(v, _)| *v)
        .unwrap_or(GpuVendor::Auto);

    let summary = gpus
        .iter()
        .map(|(_, d)| d.as_str())
        .collect::<Vec<_>>()
        .join(" + ");
    (chosen_vendor, summary)
}

fn detect_gpu() -> (GpuVendor, String) {
    match Command::new("lspci").arg("-nn").output() {
        Ok(out) if out.status.success() => {
            detect_gpu_from_lspci(&String::from_utf8_lossy(&out.stdout))
        }
        _ => (GpuVendor::Auto, "Generic / Unknown GPU".into()),
    }
}

fn detect_power_and_laptop() -> (bool, bool, Option<u8>) {
    let mut has_battery = false;
    let mut on_ac = true;
    let mut battery_pct = None;

    if let Ok(entries) = fs::read_dir("/sys/class/power_supply") {
        let mut saw_mains = false;
        let mut mains_online = false;
        let mut bat_pct_sum: u32 = 0;
        let mut bat_pct_count: u32 = 0;

        for entry in entries.flatten() {
            let p = entry.path();
            let kind = fs::read_to_string(p.join("type"))
                .unwrap_or_default()
                .trim()
                .to_string();
            if kind == "Battery" {
                let scope = fs::read_to_string(p.join("scope")).unwrap_or_default();
                if scope.trim().eq_ignore_ascii_case("Device") {
                    continue;
                }
                if let Ok(present) = fs::read_to_string(p.join("present")) {
                    if present.trim() == "0" {
                        continue;
                    }
                }
                has_battery = true;
                if let Ok(cap) = fs::read_to_string(p.join("capacity")) {
                    if let Ok(pct) = cap.trim().parse::<u8>() {
                        bat_pct_sum += pct.min(100) as u32;
                        bat_pct_count += 1;
                    }
                }
            } else if kind == "Mains" || kind == "USB" {
                saw_mains = true;
                if let Ok(online) = fs::read_to_string(p.join("online")) {
                    if online.trim() == "1" {
                        mains_online = true;
                    }
                }
            }
        }
        if let Some(avg) = bat_pct_sum.checked_div(bat_pct_count) {
            battery_pct = Some(avg.min(100) as u8);
        }
        if has_battery && saw_mains {
            on_ac = mains_online;
        }
    }

    // Chassis type fallback (DMI 8/9/10/14/31 = portable/laptop/notebook/convertible)
    let dmi_laptop = fs::read_to_string("/sys/class/dmi/id/chassis_type")
        .ok()
        .and_then(|s| s.trim().parse::<u8>().ok())
        .map(|t| matches!(t, 8 | 9 | 10 | 14 | 31))
        .unwrap_or(false);

    (has_battery || dmi_laptop, on_ac, battery_pct)
}

fn iface_is_up(iface: &str) -> bool {
    if iface == "lo" || iface.contains('/') || iface.is_empty() {
        return false;
    }
    let state_path = format!("/sys/class/net/{iface}/operstate");
    let state = fs::read_to_string(state_path).unwrap_or_default();
    matches!(state.trim(), "up" | "unknown")
}

fn detect_network_online() -> bool {
    if let Ok(routes) = fs::read_to_string("/proc/net/route") {
        for line in routes.lines().skip(1) {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 4 && cols[1] == "00000000" && iface_is_up(cols[0]) {
                return true;
            }
        }
    }
    // IPv6-only networks have default routes in /proc/net/ipv6_route:
    // col 0 = dest (32 zeros), col 1 = prefix len ("00"), col 9 = iface.
    if let Ok(routes6) = fs::read_to_string("/proc/net/ipv6_route") {
        for line in routes6.lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 10
                && cols[0] == "00000000000000000000000000000000"
                && cols[1] == "00"
                && iface_is_up(cols[9])
            {
                return true;
            }
        }
    }
    false
}

fn detect_memory_gib() -> f32 {
    let Ok(raw) = fs::read_to_string("/proc/meminfo") else {
        return 0.0;
    };
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:") {
            if let Some(kb_str) = rest.split_whitespace().next() {
                if let Ok(kb) = kb_str.parse::<u64>() {
                    return kb as f32 / (1024.0 * 1024.0);
                }
            }
        }
    }
    0.0
}

fn detect_cpu_model() -> String {
    let Ok(raw) = fs::read_to_string("/proc/cpuinfo") else {
        return "Unknown CPU".into();
    };
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("model name") {
            if let Some((_, val)) = rest.split_once(':') {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    "Unknown CPU".into()
}

pub fn format_bytes(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TIB: f64 = GIB * 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= TIB {
        format!("{:.2} TiB", b / TIB)
    } else if b >= GIB {
        format!("{:.1} GiB", b / GIB)
    } else {
        format!("{:.0} MiB", b / MIB)
    }
}

fn read_dmi_field(field: &str) -> String {
    fs::read_to_string(format!("/sys/class/dmi/id/{field}"))
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Match DMI vendor/family/product strings against verified `nixos-hardware.nixosModules.*` names.
/// A nixos-hardware module for this machine. Only `exact` matches are enabled by
/// default; guesses (unknown generation, family-wide modules) are offered but off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HwProfileMatch {
    pub attr: &'static str,
    pub exact: bool,
}

pub fn match_nixos_hardware_profile(
    vendor: &str,
    family: &str,
    product: &str,
    gpu: GpuVendor,
) -> Option<HwProfileMatch> {
    let exact = |attr: &'static str| Some(HwProfileMatch { attr, exact: true });
    let guess = |attr: &'static str| Some(HwProfileMatch { attr, exact: false });
    let v = vendor.to_ascii_lowercase();
    let f = family.to_ascii_lowercase();
    let p = product.to_ascii_lowercase();
    let all = format!("{v} {f} {p}");

    if all.contains("framework") {
        let ai300 = all.contains("ai 300") || all.contains("ai300");
        if all.contains("laptop 16") {
            if ai300 {
                return exact(if gpu == GpuVendor::Nvidia {
                    "framework-16-amd-ai-300-series-nvidia"
                } else {
                    "framework-16-amd-ai-300-series"
                });
            }
            if all.contains("7040") {
                return exact("framework-16-7040-amd");
            }
            return guess("framework");
        }
        if all.contains("laptop 12") {
            return exact("framework-12-13th-gen-intel");
        }
        if ai300 {
            return exact("framework-amd-ai-300-series");
        }
        if all.contains("7040") {
            return exact("framework-13-7040-amd");
        }
        for (gen, attr) in [
            ("13th gen", "framework-13th-gen-intel"),
            ("12th gen", "framework-12th-gen-intel"),
            ("11th gen", "framework-11th-gen-intel"),
        ] {
            if all.contains(gen) {
                return exact(attr);
            }
        }
        return guess("framework");
    }

    if all.contains("thinkpad") {
        if all.contains("t14s") {
            if all.contains("gen 4") && gpu == GpuVendor::Amd {
                return exact("lenovo-thinkpad-t14s-amd-gen4");
            }
            if all.contains("gen 1") && gpu == GpuVendor::Amd {
                return exact("lenovo-thinkpad-t14s-amd-gen1");
            }
            return guess("lenovo-thinkpad-t14s");
        }
        if all.contains("p14s") {
            if gpu == GpuVendor::Amd {
                if all.contains("gen 6") {
                    return exact("lenovo-thinkpad-p14s-amd-gen6");
                }
                if all.contains("gen 5") {
                    return exact("lenovo-thinkpad-p14s-amd-gen5");
                }
                if all.contains("gen 4") {
                    return exact("lenovo-thinkpad-p14s-amd-gen4");
                }
                if all.contains("gen 3") {
                    return exact("lenovo-thinkpad-p14s-amd-gen3");
                }
                if all.contains("gen 2") {
                    return exact("lenovo-thinkpad-p14s-amd-gen2");
                }
                if all.contains("gen 1") {
                    return exact("lenovo-thinkpad-p14s-amd-gen1");
                }
                return guess("lenovo-thinkpad-p14s-amd-gen1");
            } else {
                if all.contains("gen 5") {
                    return exact("lenovo-thinkpad-p14s-intel-gen5");
                }
                if all.contains("gen 3") {
                    return exact("lenovo-thinkpad-p14s-intel-gen3");
                }
                if all.contains("gen 2") {
                    return exact("lenovo-thinkpad-p14s-intel-gen2");
                }
                return guess("lenovo-thinkpad-p14s-intel-gen2");
            }
        }
        if all.contains("t14") {
            if gpu == GpuVendor::Amd {
                if all.contains("gen 5") {
                    return exact("lenovo-thinkpad-t14-amd-gen5");
                }
                if all.contains("gen 4") {
                    return exact("lenovo-thinkpad-t14-amd-gen4");
                }
                if all.contains("gen 3") {
                    return exact("lenovo-thinkpad-t14-amd-gen3");
                }
                if all.contains("gen 2") {
                    return exact("lenovo-thinkpad-t14-amd-gen2");
                }
                if all.contains("gen 1") {
                    return exact("lenovo-thinkpad-t14-amd-gen1");
                }
                return guess("lenovo-thinkpad-t14-amd-gen1");
            }
            if all.contains("gen 6") {
                return exact("lenovo-thinkpad-t14-intel-gen6");
            }
            if all.contains("gen 1") {
                return exact(if gpu == GpuVendor::Nvidia {
                    "lenovo-thinkpad-t14-intel-gen1-nvidia"
                } else {
                    "lenovo-thinkpad-t14-intel-gen1"
                });
            }
            return guess("lenovo-thinkpad-t14");
        }
        if all.contains("x1 yoga") {
            for (gen, attr) in [
                ("gen 8", "lenovo-thinkpad-x1-yoga-8th-gen"),
                ("8th", "lenovo-thinkpad-x1-yoga-8th-gen"),
                ("gen 7", "lenovo-thinkpad-x1-yoga-7th-gen"),
                ("7th", "lenovo-thinkpad-x1-yoga-7th-gen"),
            ] {
                if all.contains(gen) {
                    return exact(attr);
                }
            }
            return guess("lenovo-thinkpad-x1-yoga");
        }
        if all.contains("x1 nano") {
            if all.contains("gen 1") {
                return exact("lenovo-thinkpad-x1-nano-gen1");
            }
            return guess("lenovo-thinkpad-x1-nano");
        }
        if all.contains("x1 extreme") {
            for (gen, attr) in [
                ("gen 4", "lenovo-thinkpad-x1-extreme-gen4"),
                ("gen 3", "lenovo-thinkpad-x1-extreme-gen3"),
                ("gen 2", "lenovo-thinkpad-x1-extreme-gen2"),
            ] {
                if all.contains(gen) {
                    return exact(attr);
                }
            }
            return guess("lenovo-thinkpad-x1-extreme");
        }
        if all.contains("x1 carbon") {
            for (gen, attr) in [
                ("13", "lenovo-thinkpad-x1-13th-gen"),
                ("12", "lenovo-thinkpad-x1-12th-gen"),
                ("11", "lenovo-thinkpad-x1-11th-gen"),
                ("10", "lenovo-thinkpad-x1-10th-gen"),
                ("9", "lenovo-thinkpad-x1-9th-gen"),
                ("7", "lenovo-thinkpad-x1-7th-gen"),
                ("6", "lenovo-thinkpad-x1-6th-gen"),
            ] {
                if all.contains(&format!("gen {gen}")) || all.contains(&format!("{gen}th")) {
                    return exact(attr);
                }
            }
            return guess("lenovo-thinkpad-x1");
        }
        if all.contains("p1 ") || all.ends_with("p1") {
            if all.contains("gen 5") {
                return exact(if gpu == GpuVendor::Nvidia {
                    "lenovo-thinkpad-p1-gen5-nvidia"
                } else {
                    "lenovo-thinkpad-p1-gen5"
                });
            }
            if all.contains("gen 3") {
                return exact("lenovo-thinkpad-p1-gen3");
            }
            return guess("lenovo-thinkpad-p1");
        }
    }

    if all.contains("xps") {
        for (model, attr) in [
            ("9315", "dell-xps-13-9315"),
            ("9310", "dell-xps-13-9310"),
            ("9300", "dell-xps-13-9300"),
            ("7390", "dell-xps-13-7390"),
            ("9370", "dell-xps-13-9370"),
            ("9360", "dell-xps-13-9360"),
            ("9350", "dell-xps-13-9350"),
        ] {
            if all.contains(model) {
                return exact(attr);
            }
        }
        for (model, base, nv) in [
            ("9530", "dell-xps-15-9530", "dell-xps-15-9530-nvidia"),
            ("9520", "dell-xps-15-9520", "dell-xps-15-9520-nvidia"),
            ("9510", "dell-xps-15-9510", "dell-xps-15-9510-nvidia"),
            ("9500", "dell-xps-15-9500", "dell-xps-15-9500-nvidia"),
            ("7590", "dell-xps-15-7590", "dell-xps-15-7590-nvidia"),
        ] {
            if all.contains(model) {
                return exact(if gpu == GpuVendor::Nvidia { nv } else { base });
            }
        }
    }

    if all.contains("zephyrus") {
        if all.contains("ga402") {
            return exact("asus-zephyrus-ga402");
        }
        if all.contains("ga401") {
            return exact("asus-zephyrus-ga401");
        }
        if all.contains("ga503") {
            return exact("asus-zephyrus-ga503");
        }
        if all.contains("gu603") {
            return exact("asus-zephyrus-gu603h");
        }
    }

    if all.contains("rog ally") || all.contains("rc71l") {
        return exact("asus-ally-rc71l");
    }

    None
}

fn detect_dmi_and_hw_profile(gpu: GpuVendor) -> (String, Option<HwProfileMatch>) {
    let vendor = read_dmi_field("sys_vendor");
    let family = read_dmi_field("product_family");
    let product = read_dmi_field("product_name");
    let label = [vendor.as_str(), family.as_str(), product.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("to be filled by o.e.m."))
        .collect::<Vec<_>>()
        .join(" ");
    let profile = match_nixos_hardware_profile(&vendor, &family, &product, gpu);
    (label, profile)
}

fn detect_fingerprint_reader() -> bool {
    // Check common USB fingerprint reader vendors (Goodix 27c6, Synaptics 06cb, Elan 04f3, Validity 138a)
    let Ok(rd) = fs::read_dir("/sys/bus/usb/devices") else {
        return false;
    };
    for entry in rd.flatten() {
        let prod = fs::read_to_string(entry.path().join("product"))
            .unwrap_or_default()
            .to_ascii_lowercase();
        if prod.contains("fingerprint") || prod.contains("fprint") || prod.contains("touchstrip") {
            return true;
        }
    }
    false
}

/// Splits one line of `nmcli -t` output: fields are separated by `:`, and `:` / `\`
/// inside values are escaped as `\:` / `\\` (SSIDs may contain both).
fn split_nmcli_terse(line: &str) -> Vec<String> {
    let mut fields = vec![String::new()];
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                if let Some(next) = chars.next() {
                    fields.last_mut().unwrap().push(next);
                }
            }
            ':' => fields.push(String::new()),
            _ => fields.last_mut().unwrap().push(c),
        }
    }
    fields
}

pub fn parse_nmcli_wifi_list(raw: &str) -> Vec<WifiNetwork> {
    let mut nets: Vec<WifiNetwork> = Vec::new();
    for line in raw.lines() {
        let parts = split_nmcli_terse(line);
        if parts.len() < 4 {
            continue;
        }
        let ssid = parts[0].as_str();
        if ssid.trim().is_empty() || ssid == "--" {
            continue;
        }
        let signal = parts[1].trim().parse::<u8>().unwrap_or(0);
        let security = parts[2].trim();
        let active = parts[3].trim() == "yes";
        let secured = !security.is_empty() && security != "--";
        if let Some(existing) = nets.iter_mut().find(|n| n.ssid == ssid) {
            if signal > existing.signal {
                existing.signal = signal;
            }
            existing.active |= active;
        } else {
            nets.push(WifiNetwork {
                ssid: ssid.to_string(),
                signal,
                secured,
                active,
                security: if secured {
                    security.to_string()
                } else {
                    String::new()
                },
            });
        }
    }
    nets.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| b.signal.cmp(&a.signal))
    });
    nets
}

/// Blocking (seconds): call from a worker thread.
pub fn scan_wifi_networks() -> Vec<WifiNetwork> {
    let Ok(out) = Command::new("nmcli")
        .args([
            "-t",
            "-f",
            "SSID,SIGNAL,SECURITY,ACTIVE",
            "dev",
            "wifi",
            "list",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_nmcli_wifi_list(&String::from_utf8_lossy(&out.stdout))
}

/// NetworkManager key management for a PSK network from nmcli's SECURITY field.
/// Mixed WPA2/WPA3 networks use `wpa-psk`, WPA3-only ones `sae`.
pub fn wifi_key_mgmt(security: &str) -> Result<&'static str, String> {
    let s = security.to_ascii_uppercase();
    if s.contains("802.1X") {
        return Err("WPA-Enterprise (802.1X) networks are not supported in the installer".into());
    }
    if s.contains("WPA1") || s.contains("WPA2") {
        Ok("wpa-psk")
    } else if s.contains("WPA3") {
        Ok("sae")
    } else if s.contains("WEP") {
        Err("WEP networks are not supported".into())
    } else {
        Ok("wpa-psk")
    }
}

fn nmcli(args: &[&str]) -> Result<(), String> {
    let out = Command::new("nmcli")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("nmcli invocation failed: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("nmcli exited with {}", out.status)
        } else {
            err
        })
    }
}

/// Blocking (up to ~90 s): call from a worker thread.
///
/// The passphrase never appears on a command line (`/proc/*/cmdline` is world
/// readable): the profile is added without secrets and activated with a 0600
/// `passwd-file` that is wiped right after.
pub fn connect_wifi_network(
    ssid: &str,
    security: &str,
    password: Option<&str>,
) -> Result<String, String> {
    let Some(pw) = password.filter(|p| !p.is_empty()) else {
        nmcli(&["dev", "wifi", "connect", ssid])?;
        return Ok(format!("Connected to {ssid}"));
    };
    if pw.contains('\n') || pw.contains('\r') {
        return Err("The Wi-Fi password must not contain line breaks".into());
    }
    let key_mgmt = wifi_key_mgmt(security)?;
    const CON: &str = "vexel-install-wifi";
    let _ = nmcli(&["connection", "delete", "id", CON]);
    nmcli(&[
        "connection",
        "add",
        "type",
        "wifi",
        "con-name",
        CON,
        "ifname",
        "*",
        "ssid",
        ssid,
        "wifi-sec.key-mgmt",
        key_mgmt,
    ])?;

    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let secret_path = base.join(format!("vexel-wifi-{}-{nonce:x}", std::process::id()));
    let secret = crate::runner::SecretKeyFile::write_secure(
        &secret_path,
        &format!("802-11-wireless-security.psk:{pw}\n"),
    )?;
    let path_str = secret_path.display().to_string();
    let result = nmcli(&[
        "--wait",
        "60",
        "connection",
        "up",
        "id",
        CON,
        "passwd-file",
        &path_str,
    ]);
    drop(secret);
    match result {
        Ok(()) => Ok(format!("Connected to {ssid}")),
        Err(e) => {
            let _ = nmcli(&["connection", "delete", "id", CON]);
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_nixos_hardware_profiles_from_dmi() {
        assert_eq!(
            match_nixos_hardware_profile(
                "LENOVO",
                "ThinkPad T14 Gen 4",
                "21K3001AGE",
                GpuVendor::Amd
            ),
            Some(HwProfileMatch {
                attr: "lenovo-thinkpad-t14-amd-gen4",
                exact: true
            })
        );
        assert_eq!(
            match_nixos_hardware_profile(
                "Framework",
                "Laptop 13",
                "AMD Ryzen 7040Series",
                GpuVendor::Amd
            ),
            Some(HwProfileMatch {
                attr: "framework-13-7040-amd",
                exact: true
            })
        );
        assert_eq!(
            match_nixos_hardware_profile("Dell Inc.", "XPS", "XPS 15 9520", GpuVendor::Nvidia),
            Some(HwProfileMatch {
                attr: "dell-xps-15-9520-nvidia",
                exact: true
            })
        );
        assert_eq!(
            match_nixos_hardware_profile("QEMU", "Standard PC", "Q35", GpuVendor::Auto),
            None
        );
        let m = |v: &str, f: &str, p: &str, g| match_nixos_hardware_profile(v, f, p, g);
        // Framework 13 with Ryzen AI 300 is not the 7040 module
        assert_eq!(
            m(
                "Framework",
                "Laptop 13",
                "Laptop 13 (AMD Ryzen AI 300 Series)",
                GpuVendor::Amd
            ),
            Some(HwProfileMatch {
                attr: "framework-amd-ai-300-series",
                exact: true
            })
        );
        // X1 Yoga / Nano are not the X1 Carbon module
        assert_eq!(
            m("LENOVO", "ThinkPad X1 Yoga Gen 8", "21HQ", GpuVendor::Intel),
            Some(HwProfileMatch {
                attr: "lenovo-thinkpad-x1-yoga-8th-gen",
                exact: true
            })
        );
        assert_eq!(
            m("LENOVO", "ThinkPad X1 Nano Gen 2", "21E8", GpuVendor::Intel),
            Some(HwProfileMatch {
                attr: "lenovo-thinkpad-x1-nano",
                exact: false
            })
        );
        assert_eq!(
            m(
                "LENOVO",
                "ThinkPad X1 Carbon Gen 11",
                "21HM",
                GpuVendor::Intel
            ),
            Some(HwProfileMatch {
                attr: "lenovo-thinkpad-x1-11th-gen",
                exact: true
            })
        );
        // Unknown generation is only a guess
        assert_eq!(
            m("LENOVO", "ThinkPad T14 Gen 7", "21XX", GpuVendor::Intel).map(|x| x.exact),
            Some(false)
        );
    }

    #[test]
    fn parses_nmcli_wifi_list_deduplicated_and_sorted() {
        let raw = "CafeWifi:62:WPA2:no\nHomeNet:88:WPA2:yes\nCafeWifi:75:WPA2:no\n:90::no\nLab\\:5G:40:WPA3:no\n";
        let nets = parse_nmcli_wifi_list(raw);
        assert_eq!(nets.len(), 3);
        assert_eq!(nets[2].ssid, "Lab:5G");
        assert_eq!(nets[2].security, "WPA3");
        assert_eq!(wifi_key_mgmt("WPA3"), Ok("sae"));
        assert_eq!(wifi_key_mgmt("WPA2 WPA3"), Ok("wpa-psk"));
        assert!(wifi_key_mgmt("WPA2 802.1X").is_err());
        assert_eq!(nets[0].ssid, "HomeNet");
        assert!(nets[0].active);
        assert_eq!(nets[1].ssid, "CafeWifi");
        assert_eq!(nets[1].signal, 75);
    }

    #[test]
    fn lsblk_parser_filters_loop_and_marks_boot_usb_protected() {
        let sample = r#"{
          "blockdevices": [
            {
              "name": "loop0", "path": "/dev/loop0", "size": 104857600,
              "model": null, "tran": null, "rm": false, "type": "loop",
              "mountpoints": ["/nix/.ro-store"]
            },
            {
              "name": "sda", "path": "/dev/sda", "size": 16000000000,
              "model": "SanDisk Ultra", "tran": "usb", "rm": true, "type": "disk",
              "mountpoints": [null],
              "children": [
                {
                  "name": "sda1", "path": "/dev/sda1", "size": 4000000000,
                  "type": "part", "fstype": "iso9660", "label": "VEXEL_OS",
                  "mountpoints": ["/iso"]
                }
              ]
            },
            {
              "name": "nvme0n1", "path": "/dev/nvme0n1", "size": 512110190592,
              "model": "Samsung 980 PRO", "tran": "nvme", "rm": false, "type": "disk",
              "mountpoints": [null],
              "children": [
                {
                  "name": "nvme0n1p1", "path": "/dev/nvme0n1p1", "size": 1073741824,
                  "type": "part", "fstype": "vfat", "label": "ESP",
                  "mountpoints": [null]
                }
              ]
            }
          ]
        }"#;

        let disks = parse_lsblk_json(sample).unwrap();
        assert_eq!(disks.len(), 2);
        // Installable NVMe sorted first
        assert_eq!(disks[0].path, "/dev/nvme0n1");
        assert!(!disks[0].is_boot_medium);
        assert_eq!(disks[0].transport_badge(), "NVME");
        assert_eq!(disks[0].partitions.len(), 1);
        // Boot USB protected & sorted last
        assert_eq!(disks[1].path, "/dev/sda");
        assert!(disks[1].is_boot_medium);
        assert!(disks[1].removable);
    }

    #[test]
    fn target_disk_is_verified_by_identity_not_by_device_name() {
        let sample = |sdb_serial: &str, sdb_size: u64| {
            format!(
                r#"{{"blockdevices": [
                  {{"name": "sda", "path": "/dev/sda", "size": 16000000000, "model": "Live USB",
                    "serial": "LIVE1", "tran": "usb", "rm": true, "type": "disk",
                    "children": [{{"name": "sda1", "path": "/dev/sda1", "size": 4000000000,
                      "type": "part", "fstype": "iso9660", "mountpoints": ["/iso"]}}]}},
                  {{"name": "sdb", "path": "/dev/sdb", "size": {sdb_size}, "model": "Samsung SSD 870",
                    "serial": "{sdb_serial}", "tran": "sata", "rm": false, "type": "disk"}}
                ]}}"#
            )
        };
        let disks = parse_lsblk_json(&sample("S5Y1", 500107862016)).unwrap();
        let picked = disks.iter().find(|d| d.path == "/dev/sdb").unwrap();
        assert_eq!(picked.serial, "S5Y1");
        let want = picked.identity();

        assert!(verify_target_disk(&disks, "/dev/sdb", Some(&want)).is_ok());
        // Without a recorded identity (CLI) the presence and boot-medium checks still apply.
        assert!(verify_target_disk(&disks, "/dev/sdb", None).is_ok());
        assert!(verify_target_disk(&disks, "/dev/sda", None)
            .unwrap_err()
            .contains("boot medium"));
        assert!(verify_target_disk(&disks, "/dev/sdc", Some(&want))
            .unwrap_err()
            .contains("no longer present"));

        // Another disk took over the name: same model, different serial / other size.
        let swapped = parse_lsblk_json(&sample("OTHER", 500107862016)).unwrap();
        assert!(verify_target_disk(&swapped, "/dev/sdb", Some(&want))
            .unwrap_err()
            .contains("different disk"));
        let resized = parse_lsblk_json(&sample("S5Y1", 250059350016)).unwrap();
        assert!(verify_target_disk(&resized, "/dev/sdb", Some(&want)).is_err());
    }

    #[test]
    fn lspci_gpu_detection_handles_amd_intel_nvidia_and_qemu() {
        let amd = "03:00.0 VGA compatible controller [0300]: Advanced Micro Devices, Inc. [AMD/ATI] Navi 21 [Radeon RX 6800] [1002:73bf]";
        assert_eq!(detect_gpu_from_lspci(amd).0, GpuVendor::Amd);

        let intel = "00:02.0 VGA compatible controller [0300]: Intel Corporation WhiskeyLake-U GT2 [UHD Graphics 620] [8086:3ea0]";
        assert_eq!(detect_gpu_from_lspci(intel).0, GpuVendor::Intel);

        let nvidia =
            "01:00.0 3D controller [0302]: NVIDIA Corporation GA106 [GeForce RTX 3060] [10de:2503]";
        assert_eq!(detect_gpu_from_lspci(nvidia).0, GpuVendor::Nvidia);

        let virtio =
            "00:01.0 VGA compatible controller [0300]: Red Hat, Inc. Virtio 1.0 GPU [1af4:1050]";
        assert_eq!(detect_gpu_from_lspci(virtio).0, GpuVendor::Auto);
    }

    #[test]
    fn format_bytes_human_readable() {
        assert_eq!(format_bytes(32 * 1024 * 1024 * 1024), "32.0 GiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024 * 1024), "2.00 TiB");
    }
}
