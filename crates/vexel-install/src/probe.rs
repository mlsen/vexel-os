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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    pub name: String,
    pub path: String,
    pub model: String,
    pub size_bytes: u64,
    pub transport: String,
    pub removable: bool,
    pub is_boot_medium: bool,
    pub partitions: Vec<PartitionInfo>,
}

impl DiskInfo {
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
        let transport = dev.tran.as_deref().unwrap_or("").trim().to_string();
        let removable = parse_bool_val(dev.rm.as_ref());
        let is_boot_medium = device_tree_has_protected_mount(&dev);
        let mut partitions = Vec::new();
        flatten_partitions(&dev.children, &mut partitions);

        disks.push(DiskInfo {
            name: dev.name,
            path,
            model,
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
            "NAME,PATH,SIZE,MODEL,TRAN,RM,RO,TYPE,MOUNTPOINTS,FSTYPE,LABEL",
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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn lspci_gpu_detection_handles_amd_intel_nvidia_and_qemu() {
        let amd = "03:00.0 VGA compatible controller [0300]: Advanced Micro Devices, Inc. [AMD/ATI] Navi 21 [Radeon RX 6800] [1002:73bf]";
        assert_eq!(detect_gpu_from_lspci(amd).0, GpuVendor::Amd);

        let intel = "00:02.0 VGA compatible controller [0300]: Intel Corporation WhiskeyLake-U GT2 [UHD Graphics 620] [8086:3ea0]";
        assert_eq!(detect_gpu_from_lspci(intel).0, GpuVendor::Intel);

        let nvidia = "01:00.0 3D controller [0302]: NVIDIA Corporation GA106 [GeForce RTX 3060] [10de:2503]";
        assert_eq!(detect_gpu_from_lspci(nvidia).0, GpuVendor::Nvidia);

        let virtio = "00:01.0 VGA compatible controller [0300]: Red Hat, Inc. Virtio 1.0 GPU [1af4:1050]";
        assert_eq!(detect_gpu_from_lspci(virtio).0, GpuVendor::Auto);
    }

    #[test]
    fn format_bytes_human_readable() {
        assert_eq!(format_bytes(32 * 1024 * 1024 * 1024), "32.0 GiB");
        assert_eq!(format_bytes(2 * 1024 * 1024 * 1024 * 1024), "2.00 TiB");
    }
}
