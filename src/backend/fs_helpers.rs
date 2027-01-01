use std::fs;
use std::path::Path;
use std::process::Command;

use super::{product_name_cached, TEMP_MAX_MILLIC, TEMP_MIN_MILLIC};

pub fn read_file(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_string())
}

pub fn read_i64(path: &Path) -> Option<i64> {
    read_file(path)?.parse::<i64>().ok()
}

pub fn read_u64(path: &Path) -> Option<u64> {
    read_file(path)?.parse::<u64>().ok()
}

pub fn read_u32(path: &Path) -> Option<u32> {
    read_file(path)?.parse::<u32>().ok()
}

pub fn read_f64(path: &Path) -> Option<f64> {
    read_file(path)?.parse::<f64>().ok()
}

pub fn system_value(path: &str) -> String {
    read_file(Path::new(path)).unwrap_or_else(|| "Unavailable".to_string())
}

pub fn hwmon_entries() -> Vec<fs::DirEntry> {
    let mut entries: Vec<fs::DirEntry> = fs::read_dir("/sys/class/hwmon")
        .map(|iter| iter.flatten().collect())
        .unwrap_or_default();
    entries.sort_by_key(|entry| entry.file_name());
    entries
}

pub fn is_drm_card_name(name: &str) -> bool {
    name.strip_prefix("card")
        .is_some_and(|rest| !rest.is_empty() && rest.chars().all(|c| c.is_ascii_digit()))
}

pub fn drm_card_entries() -> Vec<fs::DirEntry> {
    let mut entries: Vec<fs::DirEntry> = fs::read_dir("/sys/class/drm")
        .map(|iter| {
            iter.flatten()
                .filter(|entry| is_drm_card_name(&entry.file_name().to_string_lossy()))
                .collect()
        })
        .unwrap_or_default();
    entries.sort_by_key(|entry| entry.file_name());
    entries
}

pub fn driver_name(device: &Path) -> String {
    fs::read_link(device.join("driver"))
        .ok()
        .and_then(|path| path.file_name().map(|name| name.to_string_lossy().to_string()))
        .unwrap_or_else(|| "unknown driver".to_string())
}

pub fn sensor_label(path: &Path, filename: &str) -> String {
    filename
        .strip_suffix("_input")
        .and_then(|stem| path.parent().map(|parent| parent.join(format!("{stem}_label"))))
        .and_then(|label_path| read_file(&label_path))
        .unwrap_or_else(|| filename.trim_end_matches("_input").to_string())
}

pub fn is_valid_temp_millic(value: i64) -> bool {
    (TEMP_MIN_MILLIC..=TEMP_MAX_MILLIC).contains(&value)
}

pub fn is_cpu_thermal_controller(controller: &str) -> bool {
    let name = controller.to_ascii_lowercase();
    name.contains("coretemp")
        || name.contains("k10temp")
        || name.contains("zenpower")
        || name.contains("cpu_thermal")
}

pub fn confirmed_fan_count(controller: &str) -> Option<usize> {
    let product = product_name_cached();
    (controller == "msi_wmi_platform" && product.starts_with("Vector 16 HX AI")).then_some(2)
}

pub fn parse_fan_channel(filename: &str) -> Option<usize> {
    filename
        .strip_prefix("fan")?
        .split('_')
        .next()?
        .parse::<usize>()
        .ok()
}

pub fn run_nvidia_smi(args: &[&str]) -> Option<String> {
    let output = Command::new("nvidia-smi").args(args).output().ok()?;
    if output.status.success() {
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        None
    }
}

pub fn platform_profile() -> String {
    let manufacturer = system_value("/sys/class/dmi/id/sys_vendor");
    let product = system_value("/sys/class/dmi/id/product_name");
    let vendor = manufacturer.to_ascii_lowercase();

    let family = if vendor.contains("micro-star") || vendor.contains("msi") {
        "MSI"
    } else if vendor.contains("asus") {
        "ASUS"
    } else if vendor.contains("lenovo") {
        "Lenovo"
    } else if vendor.contains("dell") {
        "Dell"
    } else if vendor.contains("hewlett") || vendor == "hp" {
        "HP"
    } else if vendor.contains("acer") {
        "Acer"
    } else if vendor.contains("valve") {
        "Valve"
    } else {
        "Generic"
    };

    if family == "MSI" && product.starts_with("Vector 16 HX AI") {
        format!("{family} | known Vector 16 HX AI chassis profile")
    } else {
        format!("{family} | generic Linux interfaces; no model-specific control profile applied")
    }
}
