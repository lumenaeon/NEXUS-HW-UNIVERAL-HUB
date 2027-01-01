use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::fs_helpers::{
    confirmed_fan_count, drm_card_entries, driver_name, is_cpu_thermal_controller,
    is_valid_temp_millic, parse_fan_channel, platform_profile, read_f64, read_file, read_i64,
    read_u32, read_u64, run_nvidia_smi, sensor_label, system_value,
};
use super::{Domain, DomainSnapshot, EntryKind, ExposureEntry, ExposureSnapshot, PolicyDrift, VERSION};

pub fn cpu_model() -> String {
    read_file(Path::new("/proc/cpuinfo"))
        .and_then(|info| {
            info.lines()
                .find(|line| line.starts_with("model name"))
                .map(|line| {
                    line.split_once(':')
                        .map(|(_, value)| value.trim().to_string())
                        .unwrap_or_else(|| line.to_string())
                })
        })
        .unwrap_or_else(|| "Unavailable".to_string())
}

pub fn memory_summary() -> String {
    let Some(info) = read_file(Path::new("/proc/meminfo")) else {
        return "Unavailable".to_string();
    };

    let parse_kib = |label: &str| {
        info.lines()
            .find(|line| line.starts_with(label))
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|value| value.parse::<u64>().ok())
    };

    if let (Some(total), Some(available)) = (parse_kib("MemTotal:"), parse_kib("MemAvailable:")) {
        let used = total.saturating_sub(available);
        let gib = 1024.0 * 1024.0;
        format!("{:.1} / {:.1} GiB used", used as f64 / gib, total as f64 / gib)
    } else {
        "Unavailable".to_string()
    }
}

pub fn fan_summary() -> String {
    let mut fans = Vec::new();

    for entry in super::fs_helpers::hwmon_entries() {
        let path = entry.path();
        let controller = read_file(&path.join("name"))
            .unwrap_or_else(|| "unknown controller".to_string());
        let Ok(files) = fs::read_dir(&path) else {
            continue;
        };

        for file in files.flatten() {
            let filename = file.file_name().to_string_lossy().to_string();
            let Some(channel) = filename
                .strip_prefix("fan")
                .and_then(|name| name.strip_suffix("_input"))
                .and_then(|number| number.parse::<usize>().ok())
            else {
                continue;
            };

            if confirmed_fan_count(&controller).is_some_and(|count| channel > count) {
                continue;
            }

            if let Some(rpm) = read_u32(&file.path()) {
                fans.push(format!("{controller} F{channel}: {rpm} RPM"));
            }
        }
    }

    fans.sort();
    fans.dedup();

    if fans.is_empty() {
        "No fan tachometers exposed by detected hwmon drivers".to_string()
    } else {
        fans.join(" | ")
    }
}

pub fn cpu_temperature() -> String {
    let mut fallback = None;

    for entry in super::fs_helpers::hwmon_entries() {
        let path = entry.path();
        let controller = read_file(&path.join("name")).unwrap_or_default();
        if !is_cpu_thermal_controller(&controller) {
            continue;
        }

        let Ok(files) = fs::read_dir(&path) else {
            continue;
        };
        let mut files: Vec<_> = files.flatten().collect();
        files.sort_by_key(|file| file.file_name());

        for file in files {
            let filename = file.file_name().to_string_lossy().to_string();
            if !filename.starts_with("temp") || !filename.ends_with("_input") {
                continue;
            }

            let Some(value) = read_i64(&file.path()) else {
                continue;
            };
            if !is_valid_temp_millic(value) {
                continue;
            }

            let reading = format!("{:.1} °C", value as f64 / 1000.0);
            let label = sensor_label(&file.path(), &filename).to_ascii_lowercase();
            if label.contains("package") || label.contains("tctl") || label.contains("tdie") {
                return reading;
            }
            if fallback.is_none() {
                fallback = Some(reading);
            }
        }
    }

    fallback.unwrap_or_else(|| "Unavailable".to_string())
}

fn gpu_hwmon_readings(device: &Path) -> Vec<String> {
    let Ok(gpu_device) = fs::canonicalize(device) else {
        return Vec::new();
    };

    let mut readings = Vec::new();
    for entry in super::fs_helpers::hwmon_entries() {
        let Ok(sensor_device) = fs::canonicalize(entry.path().join("device")) else {
            continue;
        };
        if sensor_device != gpu_device {
            continue;
        }

        let controller = read_file(&entry.path().join("name"))
            .unwrap_or_else(|| "hwmon".to_string());
        let Ok(files) = fs::read_dir(entry.path()) else {
            continue;
        };

        let mut controller_readings = Vec::new();
        let mut files: Vec<_> = files.flatten().collect();
        files.sort_by_key(|file| file.file_name());

        for file in files {
            let filename = file.file_name().to_string_lossy().to_string();
            if filename.starts_with("temp") && filename.ends_with("_input") {
                if let Some(raw) = read_i64(&file.path()) {
                    if is_valid_temp_millic(raw) {
                        let label = sensor_label(&file.path(), &filename);
                        controller_readings.push(format!("{label} {:.1} °C", raw as f64 / 1000.0));
                    }
                }
            } else if filename.starts_with("fan") && filename.ends_with("_input") {
                if let Some(raw) = read_u64(&file.path()) {
                    controller_readings
                        .push(format!("{} {raw} RPM", filename.trim_end_matches("_input")));
                }
            } else if filename.starts_with("power")
                && (filename.ends_with("_average") || filename.ends_with("_input"))
            {
                if let Some(raw) = read_u64(&file.path()) {
                    controller_readings.push(format!("{filename} {:.1} W", raw as f64 / 1_000_000.0));
                }
            }
        }

        if !controller_readings.is_empty() {
            readings.push(format!("sensor: {controller}"));
            readings.extend(controller_readings);
        }
    }

    readings
}

fn append_sysfs_metric(
    results: &mut Vec<String>,
    device: &Path,
    filename: &str,
    label: &str,
    divisor: f64,
    suffix: &str,
) {
    if let Some(value) = read_f64(&device.join(filename)) {
        results.push(format!("{label}: {:.1}{suffix}", value / divisor));
    }
}

pub fn graphics_summary() -> Vec<String> {
    let cards = drm_card_entries();
    if cards.is_empty() {
        return vec!["No DRM GPU devices detected".to_string()];
    }

    let mut results = Vec::new();
    for entry in cards {
        let name = entry.file_name().to_string_lossy().to_string();
        let device = entry.path().join("device");
        let vendor = read_file(&device.join("vendor")).unwrap_or_default();
        let driver = driver_name(&device);

        match vendor.as_str() {
            "0x10de" => {
                let output = run_nvidia_smi(&[
                    "--query-gpu=name,temperature.gpu,utilization.gpu,memory.used,memory.total,power.draw",
                    "--format=csv,noheader,nounits",
                ]);
                match output {
                    Some(stdout) => {
                        let mut found = false;
                        for line in stdout.lines() {
                            let fields: Vec<&str> = line.split(',').map(str::trim).collect();
                            if fields.len() >= 6 {
                                results.push(format!(
                                    "{}: {} °C | {}% load | {} W | VRAM {} / {} MiB",
                                    fields[0], fields[1], fields[2], fields[5], fields[3], fields[4]
                                ));
                                found = true;
                            }
                        }
                        if !found {
                            results.push(format!("{name}: NVIDIA GPU detected; no telemetry returned"));
                        }
                    }
                    None => results.push(format!("{name}: NVIDIA GPU detected; nvidia-smi unavailable")),
                }
            }
            "0x1002" => {
                results.push(format!("{name}: AMD GPU ({driver})"));
                let mut metrics = Vec::new();
                append_sysfs_metric(&mut metrics, &device, "gpu_busy_percent", "load", 1.0, "%");
                append_sysfs_metric(&mut metrics, &device, "mem_info_vram_used", "VRAM used", 1_048_576.0, " MiB");
                append_sysfs_metric(&mut metrics, &device, "mem_info_vram_total", "VRAM total", 1_048_576.0, " MiB");
                append_sysfs_metric(&mut metrics, &device, "mem_info_vis_vram_used", "Visible VRAM used", 1_048_576.0, " MiB");
                metrics.extend(gpu_hwmon_readings(&device));
                if metrics.is_empty() {
                    results.push("  No generic AMD telemetry attributes exposed by this driver".to_string());
                } else {
                    results.extend(metrics.into_iter().map(|line| format!("  {line}")));
                }
            }
            "0x8086" => {
                results.push(format!("{name}: Intel GPU ({driver})"));
                let mut metrics = Vec::new();
                append_sysfs_metric(&mut metrics, &device, "gpu_busy_percent", "load", 1.0, "%");
                append_sysfs_metric(&mut metrics, &device, "gt_act_freq_mhz", "GT active frequency", 1.0, " MHz");
                append_sysfs_metric(&mut metrics, &device, "gt_cur_freq_mhz", "GT current frequency", 1.0, " MHz");
                metrics.extend(gpu_hwmon_readings(&device));
                if metrics.is_empty() {
                    results.push("  No generic Intel telemetry attributes exposed by this driver".to_string());
                } else {
                    results.extend(metrics.into_iter().map(|line| format!("  {line}")));
                }
            }
            _ => {
                results.push(format!("{name}: GPU vendor {vendor} ({driver})"));
                let metrics = gpu_hwmon_readings(&device);
                if metrics.is_empty() {
                    results.push("  No generic GPU telemetry exposed".to_string());
                } else {
                    results.extend(metrics.into_iter().map(|line| format!("  {line}")));
                }
            }
        }
    }

    results
}

pub fn other_temperatures() -> Vec<String> {
    let mut results = Vec::new();

    for entry in super::fs_helpers::hwmon_entries() {
        let path = entry.path();
        let controller = read_file(&path.join("name")).unwrap_or_else(|| "Unknown".to_string());
        if is_cpu_thermal_controller(&controller) {
            continue;
        }

        let Ok(files) = fs::read_dir(&path) else {
            continue;
        };
        let mut files: Vec<_> = files.flatten().collect();
        files.sort_by_key(|file| file.file_name());

        for file in files {
            let filename = file.file_name().to_string_lossy().to_string();
            if !filename.starts_with("temp") || !filename.ends_with("_input") {
                continue;
            }

            let label = filename
                .strip_suffix("_input")
                .map(|prefix| path.join(format!("{prefix}_label")))
                .as_deref()
                .and_then(read_file);

            if controller == "nvme" && label.as_deref() != Some("Composite") {
                continue;
            }

            let Some(value) = read_i64(&file.path()) else {
                continue;
            };
            if !is_valid_temp_millic(value) {
                continue;
            }

            let description = label.unwrap_or_else(|| filename.replace("_input", ""));
            let display_name = if controller == "nvme" {
                let drive = fs::canonicalize(&path)
                    .ok()
                    .and_then(|canonical| {
                        canonical
                            .components()
                            .map(|c| c.as_os_str().to_string_lossy().to_string())
                            .find(|part| {
                                part.starts_with("nvme")
                                    && part[4..].chars().next().is_some_and(|c| c.is_ascii_digit())
                            })
                    })
                    .unwrap_or_else(|| "NVMe".to_string());
                format!("{drive} {description}")
            } else {
                format!("{controller} {description}")
            };

            results.push(format!("{display_name}: {:.1} °C", value as f64 / 1000.0));
        }
    }

    results
}

pub fn graphics_inventory() -> Vec<String> {
    let cards = drm_card_entries();
    if cards.is_empty() {
        return vec!["No DRM graphics devices found".to_string()];
    }

    cards
        .into_iter()
        .map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            let device = entry.path().join("device");
            let vendor = read_file(&device.join("vendor")).unwrap_or_else(|| "?".to_string());
            let device_id = read_file(&device.join("device")).unwrap_or_else(|| "?".to_string());
            let driver = driver_name(&device);
            format!("{name}: vendor {vendor}, device {device_id}, driver {driver}")
        })
        .collect()
}

pub fn storage_inventory() -> Vec<String> {
    let mut results = Vec::new();

    if let Ok(entries) = fs::read_dir("/sys/block") {
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|entry| entry.file_name());

        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram") {
                continue;
            }
            let model = read_file(&entry.path().join("device/model"));
            results.push(model.map(|m| format!("{name} — {m}")).unwrap_or(name));
        }
    }

    if results.is_empty() {
        results.push("No block devices found".to_string());
    }
    results
}

pub fn sensor_inventory() -> Vec<String> {
    let mut names: Vec<String> = super::fs_helpers::hwmon_entries()
        .iter()
        .map(|entry| {
            read_file(&entry.path().join("name")).unwrap_or_else(|| "Unknown".to_string())
        })
        .collect();
    names.sort();
    names.dedup();

    if names.is_empty() {
        names.push("No hardware monitoring interfaces found".to_string());
    }
    names
}

fn capability_access(path: &Path) -> String {
    let Ok(metadata) = fs::metadata(path) else {
        return "access unknown".to_string();
    };
    if metadata.permissions().mode() & 0o222 != 0 {
        "write-bit".to_string()
    } else {
        "read-only".to_string()
    }
}

fn attribute_kind(filename: &str, domain: Domain) -> Option<EntryKind> {
    let name = filename.to_ascii_lowercase();
    match domain {
        Domain::Cpu => {
            if matches!(
                name.as_str(),
                "scaling_governor"
                    | "scaling_min_freq"
                    | "scaling_max_freq"
                    | "scaling_setspeed"
                    | "max_perf_pct"
                    | "min_perf_pct"
                    | "no_turbo"
                    | "hwp_dynamic_boost"
                    | "energy_performance_preference"
            ) {
                Some(EntryKind::ControlCandidate)
            } else if matches!(
                name.as_str(),
                "scaling_cur_freq"
                    | "cpuinfo_min_freq"
                    | "cpuinfo_max_freq"
                    | "scaling_available_governors"
                    | "scaling_available_frequencies"
                    | "energy_performance_available_preferences"
                    | "status"
            ) {
                Some(EntryKind::Info)
            } else {
                None
            }
        }
        Domain::Battery => {
            if name.starts_with("charge_control_")
                || name.starts_with("charge_behaviour")
                || name == "charge_type"
            {
                Some(EntryKind::ControlCandidate)
            } else if matches!(
                name.as_str(),
                "status" | "capacity" | "health" | "technology" | "cycle_count" | "charge_full"
                    | "charge_full_design" | "current_now" | "voltage_now" | "power_now"
                    | "energy_now" | "energy_full"
            ) {
                Some(EntryKind::Info)
            } else {
                None
            }
        }
        Domain::FansAndSensors => {
            if name.starts_with("pwm")
                || name
                    .strip_prefix("fan")
                    .and_then(|rest| rest.strip_suffix("_target"))
                    .is_some_and(|number| !number.is_empty() && number.chars().all(|c| c.is_ascii_digit()))
            {
                Some(EntryKind::ControlCandidate)
            } else if name.starts_with("temp")
                && ["_max", "_crit", "_max_hyst", "_crit_hyst", "_offset", "_emergency"]
                    .iter()
                    .any(|suffix| name.ends_with(suffix))
            {
                Some(EntryKind::Limit)
            } else if (name.starts_with("fan")
                || name.starts_with("temp")
                || name.starts_with("in")
                || name.starts_with("curr")
                || name.starts_with("power")
                || name.starts_with("energy"))
                && name.ends_with("_input")
            {
                Some(EntryKind::Info)
            } else {
                None
            }
        }
        Domain::StoragePower | Domain::UsbPower => {
            if matches!(
                name.as_str(),
                "control"
                    | "autosuspend_delay_ms"
                    | "wakeup"
                    | "runtime_auto"
                    | "link_power_management_policy"
            ) {
                Some(EntryKind::ControlCandidate)
            } else if matches!(name.as_str(), "runtime_status" | "autosuspend") {
                Some(EntryKind::Info)
            } else {
                None
            }
        }
        Domain::Gpu => None,
        Domain::Rgb => {
            if matches!(
                name.as_str(),
                "brightness"
                    | "multi_intensity"
                    | "color"
                    | "mode"
                    | "effect"
                    | "speed"
                    | "direction"
                    | "matrix_effect_none"
                    | "matrix_effect_static"
                    | "matrix_effect_spectrum"
                    | "matrix_effect_wave"
                    | "matrix_effect_breath"
            ) {
                Some(EntryKind::ControlCandidate)
            } else if matches!(
                name.as_str(),
                "max_brightness" | "multi_index" | "trigger" | "device_type"
            ) {
                Some(EntryKind::Info)
            } else {
                None
            }
        }
        Domain::Firmware => {
            if name == "platform_profile"
                || (name.starts_with("constraint_") && name.ends_with("_power_limit_uw"))
            {
                Some(EntryKind::ControlCandidate)
            } else if name == "platform_profile_choices"
                || name == "name"
                || name == "energy_uj"
                || name == "max_energy_range_uj"
                || (name.starts_with("constraint_") && name.ends_with("_time_window_us"))
            {
                Some(EntryKind::Info)
            } else {
                None
            }
        }
    }
}

fn invalid_hwmon_temperature(filename: &str, raw: &str) -> bool {
    let is_temperature = filename.starts_with("temp")
        && ["_input", "_max", "_crit", "_max_hyst", "_crit_hyst", "_offset", "_emergency"]
            .iter()
            .any(|suffix| filename.ends_with(suffix));

    if !is_temperature {
        return false;
    }

    raw.parse::<i64>()
        .is_ok_and(|value| !is_valid_temp_millic(value))
}

fn display_interface_path(path: &Path, domain: Domain) -> String {
    let full = path.to_string_lossy();
    let relative = match domain {
        Domain::Cpu => full.strip_prefix("/sys/devices/system/cpu/cpufreq/"),
        Domain::Battery => full.strip_prefix("/sys/class/power_supply/"),
        Domain::FansAndSensors => full.strip_prefix("/sys/class/hwmon/"),
        Domain::StoragePower => full.strip_prefix("/sys/block/"),
        Domain::UsbPower => full.strip_prefix("/sys/bus/usb/devices/"),
        Domain::Gpu => None,
        Domain::Rgb => full
            .strip_prefix("/sys/class/leds/")
            .or_else(|| full.strip_prefix("/sys/bus/hid/drivers/razerkbd/"))
            .or_else(|| full.strip_prefix("/sys/bus/hid/drivers/razermouse/")),
        Domain::Firmware => full
            .strip_prefix("/sys/firmware/acpi/")
            .or_else(|| full.strip_prefix("/sys/class/powercap/")),
    };
    relative.unwrap_or(full.as_ref()).to_string()
}

fn add_entry(
    path: &Path,
    domain: Domain,
    device: String,
    out: &mut Vec<ExposureEntry>,
    seen: &mut HashSet<PathBuf>,
) {
    let Some(filename) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    let Some(kind) = attribute_kind(filename, domain) else {
        return;
    };

    if domain == Domain::FansAndSensors {
        let controller = path
            .parent()
            .and_then(|parent| read_file(&parent.join("name")))
            .unwrap_or_default();

        if controller == "BAT1"
            && matches!(filename, "curr1_input" | "in0_input" | "power1_input" | "energy1_input")
        {
            return;
        }

        if filename.starts_with("fan") {
            if let Some(number) = parse_fan_channel(filename) {
                if confirmed_fan_count(&controller).is_some_and(|count| number > count) {
                    return;
                }
            }
        }
    }

    let identity = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !seen.insert(identity) {
        return;
    }

    let raw_value = read_file(path);
    let unsupported = raw_value.as_deref().is_some_and(|value| {
        value.eq_ignore_ascii_case("<unsupported>")
            || value.eq_ignore_ascii_case("unsupported")
            || value.eq_ignore_ascii_case("n/a")
    });
    let empty = raw_value.as_deref().is_some_and(str::is_empty);

    let mut display_kind = kind;
    let mut access = capability_access(path);
    let mut value = match raw_value {
        Some(_) if unsupported => {
            display_kind = EntryKind::Unsupported;
            access = "not supported by driver".to_string();
            "driver reports unsupported".to_string()
        }
        Some(value) if invalid_hwmon_temperature(filename, &value) => {
            display_kind = EntryKind::Invalid;
            access = "outside plausible temperature range".to_string();
            format!("invalid raw value {value}")
        }
        Some(_) if empty => "<empty>".to_string(),
        Some(value) if value.chars().count() > 48 => {
            format!("{}…", value.chars().take(48).collect::<String>())
        }
        Some(value) => value,
        None => "<unreadable>".to_string(),
    };

    let is_sensor_input = domain == Domain::FansAndSensors
        && (filename.starts_with("temp")
            || filename.starts_with("fan")
            || filename.starts_with("in")
            || filename.starts_with("curr")
            || filename.starts_with("power")
            || filename.starts_with("energy"))
        && filename.ends_with("_input");

    let device = if is_sensor_input {
        let label = sensor_label(path, filename);
        if filename.starts_with("fan") && value == "0" {
            let controller = path
                .parent()
                .and_then(|parent| read_file(&parent.join("name")))
                .unwrap_or_default();
            value = if parse_fan_channel(filename)
                .is_some_and(|n| confirmed_fan_count(&controller).is_some_and(|count| n <= count))
            {
                "0 RPM".to_string()
            } else {
                "0 (unconfirmed channel)".to_string()
            };
        }
        format!("{device} / {label}")
    } else {
        device
    };

    let constraints = detect_constraints(path, domain);
    out.push(ExposureEntry {
        device,
        path: display_interface_path(path, domain),
        value,
        access,
        constraints,
        kind: display_kind,
    });
}

fn scan_directory(
    directory: &Path,
    domain: Domain,
    device: String,
    out: &mut Vec<ExposureEntry>,
    seen: &mut HashSet<PathBuf>,
) {
    let Ok(entries) = fs::read_dir(directory) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        if fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
            add_entry(&path, domain, device.clone(), out, seen);
        }
    }
}

fn is_razer_vid_pid(vid: &str, pid: &str) -> bool {
    vid.eq_ignore_ascii_case("1532") && !pid.is_empty()
}

pub fn scan_rgb_inventory() -> Vec<String> {
    let mut found = Vec::new();

    if let Ok(entries) = fs::read_dir("/sys/class/leds") {
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            let max_b = read_file(&entry.path().join("max_brightness"))
                .unwrap_or_else(|| "?".to_string());
            let has_multi = entry.path().join("multi_intensity").exists();
            let tag = if has_multi { "RGB/multi" } else { "LED/backlight" };
            found.push(format!("{name} [{tag}, max={max_b}]"));
        }
    }

    if let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") {
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let Some(vid) = read_file(&entry.path().join("idVendor")) else {
                continue;
            };
            let pid = read_file(&entry.path().join("idProduct")).unwrap_or_default();
            if is_razer_vid_pid(&vid, &pid) {
                let prod = read_file(&entry.path().join("product"))
                    .unwrap_or_else(|| "Razer USB device".to_string());
                found.push(format!("Razer USB: {prod} ({vid}:{pid})"));
            }
        }
    }

    if Path::new("/dev/openrazer").exists() || Path::new("/run/openrazer").exists() {
        found.push("Backend detected: OpenRazer daemon/socket".to_string());
    }
    if Command::new("liquidctl").arg("--version").output().is_ok_and(|o| o.status.success()) {
        found.push("Backend detected: liquidctl CLI".to_string());
    }

    found
}

fn detect_constraints(path: &Path, domain: Domain) -> Option<String> {
    let parent = path.parent()?;
    let filename = path.file_name()?.to_str()?;

    match domain {
        Domain::Cpu => {
            if filename == "scaling_governor" {
                return read_file(&parent.join("scaling_available_governors"))
                    .map(|s| format!("choices: {s}"));
            }
            if filename == "energy_performance_preference" {
                return read_file(&parent.join("energy_performance_available_preferences"))
                    .map(|s| format!("choices: {s}"));
            }
            if filename == "scaling_min_freq" || filename == "scaling_max_freq" {
                let min_f = read_file(&parent.join("cpuinfo_min_freq"));
                let max_f = read_file(&parent.join("cpuinfo_max_freq"));
                if min_f.is_some() || max_f.is_some() {
                    return Some(format!(
                        "range: {}..{} kHz",
                        min_f.unwrap_or_else(|| "?".to_string()),
                        max_f.unwrap_or_else(|| "?".to_string())
                    ));
                }
            }
            None
        }
        Domain::Rgb => {
            if filename == "brightness" {
                return read_file(&parent.join("max_brightness")).map(|m| format!("max: {m}"));
            }
            None
        }
        Domain::Firmware => {
            if filename == "platform_profile" {
                return read_file(&parent.join("platform_profile_choices"))
                    .map(|s| format!("choices: {s}"));
            }
            None
        }
        _ => None,
    }
}

fn detected_power_daemons() -> Vec<&'static str> {
    let candidates = [
        "power-profiles-daemon",
        "tuned",
        "tlp",
        "thermald",
        "openrazer-daemon",
    ];
    let mut active = Vec::new();
    for name in candidates {
        let running = Command::new("pgrep")
            .args(["-x", name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if running {
            active.push(name);
        }
    }
    active
}

pub fn scan_domain(domain: Domain) -> DomainSnapshot {
    let mut entries = Vec::new();
    let mut notes = Vec::new();
    let mut seen = HashSet::new();
    let mut policy_drift = None;

    match domain {
        Domain::Cpu => {
            let root = Path::new("/sys/devices/system/cpu/cpufreq");
            if let Ok(dir) = fs::read_dir(root) {
                let mut policies: Vec<_> = dir
                    .flatten()
                    .filter(|entry| entry.file_name().to_string_lossy().starts_with("policy"))
                    .collect();
                policies.sort_by_key(|entry| entry.file_name());

                if !policies.is_empty() {
                    let mut governors = BTreeMap::new();
                    let mut epp = BTreeMap::new();
                    for policy in &policies {
                        if let Some(gov) = read_file(&policy.path().join("scaling_governor")) {
                            *governors.entry(gov).or_insert(0) += 1;
                        }
                        if let Some(pref) =
                            read_file(&policy.path().join("energy_performance_preference"))
                        {
                            *epp.entry(pref).or_insert(0) += 1;
                        }
                    }

                    let score_policy = |entry: &fs::DirEntry| {
                        [
                            "cpuinfo_max_freq",
                            "cpuinfo_min_freq",
                            "scaling_cur_freq",
                            "scaling_governor",
                            "scaling_max_freq",
                            "scaling_min_freq",
                            "scaling_available_governors",
                            "energy_performance_preference",
                        ]
                        .iter()
                        .filter(|name| read_file(&entry.path().join(name)).is_some())
                        .count()
                    };

                    if let Some(policy) = policies.iter().max_by_key(|entry| score_policy(entry)) {
                        let policy_name = policy.file_name().to_string_lossy().to_string();
                        scan_directory(
                            &policy.path(),
                            domain,
                            format!("CPU {policy_name} ({} policies)", policies.len()),
                            &mut entries,
                            &mut seen,
                        );
                    }

                    policy_drift = Some(PolicyDrift {
                        count: policies.len(),
                        governors,
                        epp,
                    });
                }
            }
            scan_directory(Path::new("/sys/devices/system/cpu/intel_pstate"), domain, "Intel P-State".to_string(), &mut entries, &mut seen);
            scan_directory(Path::new("/sys/devices/system/cpu/amd_pstate"), domain, "AMD P-State".to_string(), &mut entries, &mut seen);
        }
        Domain::Battery | Domain::FansAndSensors => {
            let root = if domain == Domain::Battery {
                "/sys/class/power_supply"
            } else {
                "/sys/class/hwmon"
            };
            if let Ok(dir) = fs::read_dir(root) {
                let mut items: Vec<_> = dir.flatten().collect();
                items.sort_by_key(|entry| entry.file_name());
                for entry in items {
                    let device = if domain == Domain::FansAndSensors {
                        let name = read_file(&entry.path().join("name"))
                            .unwrap_or_else(|| "unknown controller".to_string());
                        let hwmon_id = entry.file_name().to_string_lossy().to_string();
                        format!("{name} ({hwmon_id})")
                    } else {
                        entry.file_name().to_string_lossy().to_string()
                    };
                    scan_directory(&entry.path(), domain, device, &mut entries, &mut seen);
                }
            }
        }
        Domain::StoragePower => {
            if let Ok(dir) = fs::read_dir("/sys/block") {
                let mut items: Vec<_> = dir.flatten().collect();
                items.sort_by_key(|entry| entry.file_name());
                for entry in items {
                    let name = entry.file_name().to_string_lossy().to_string();
                    if name.starts_with("loop") || name.starts_with("ram") || name.starts_with("zram") {
                        continue;
                    }
                    scan_directory(&entry.path().join("device/power"), domain, format!("Block device {name}"), &mut entries, &mut seen);
                    scan_directory(&entry.path().join("power"), domain, format!("Block device {name}"), &mut entries, &mut seen);
                }
            }
        }
        Domain::UsbPower => {
            if let Ok(dir) = fs::read_dir("/sys/bus/usb/devices") {
                let mut items: Vec<_> = dir.flatten().collect();
                items.sort_by_key(|entry| entry.file_name());
                for entry in items {
                    let device = entry.file_name().to_string_lossy().to_string();
                    scan_directory(&entry.path().join("power"), domain, format!("USB device {device}"), &mut entries, &mut seen);
                }
            }
        }
        Domain::Gpu => {
            let drm_vendors: HashSet<String> = drm_card_entries()
                .into_iter()
                .filter_map(|entry| read_file(&entry.path().join("device/vendor")))
                .collect();

            if drm_vendors.contains("0x10de") {
                match run_nvidia_smi(&["-q"]) {
                    Some(data) => {
                        let mut shown = 0usize;
                        for line in data
                            .lines()
                            .filter(|line| {
                                let value = line.to_ascii_lowercase();
                                value.contains("power limit")
                                    || value.contains("applications clocks")
                                    || value.contains("fan speed")
                                    || value.contains("performance state")
                            })
                            .take(6)
                        {
                            notes.push(line.trim().to_string());
                            shown += 1;
                        }
                        if shown == 0 {
                            notes.push("nvidia-smi responds; no matching fields reported.".to_string());
                        }
                        notes.push("Backend: NVIDIA nvidia-smi (query only)".to_string());
                    }
                    None => notes.push("NVIDIA device detected; nvidia-smi unavailable.".to_string()),
                }
            }
            if drm_vendors.contains("0x1002") {
                notes.push("AMD GPU detected; generic hwmon/DRM interfaces are used where exposed.".to_string());
            }
            if drm_vendors.contains("0x8086") {
                notes.push("Intel GPU detected; generic hwmon/DRM interfaces are used where exposed.".to_string());
            }
        }
        Domain::Rgb => {
            let mut seen_rgb = HashSet::new();
            if let Ok(dir) = fs::read_dir("/sys/class/leds") {
                let mut items: Vec<_> = dir.flatten().collect();
                items.sort_by_key(|e| e.file_name());
                for item in items {
                    let name = item.file_name().to_string_lossy().to_string();
                    scan_directory(&item.path(), domain, format!("LED {name}"), &mut entries, &mut seen_rgb);
                }
            }

            for driver_dir in [
                "/sys/bus/hid/drivers/razerkbd",
                "/sys/bus/hid/drivers/razermouse",
                "/sys/bus/hid/drivers/razeraccessory",
            ] {
                let path = Path::new(driver_dir);
                if let Ok(dir) = fs::read_dir(path) {
                    let mut items: Vec<_> = dir.flatten().collect();
                    items.sort_by_key(|e| e.file_name());
                    for item in items {
                        let dev_name = item.file_name().to_string_lossy().to_string();
                        if item.path().is_dir() {
                            scan_directory(&item.path(), domain, format!("Razer HID {dev_name}"), &mut entries, &mut seen_rgb);
                        }
                    }
                }
            }

            let detected = scan_rgb_inventory();
            if detected.is_empty() {
                notes.push("No sysfs LEDs, Razer HID nodes, or RGB backends detected.".to_string());
            } else {
                for item in detected {
                    notes.push(format!("Detected: {item}"));
                }
            }
            notes.push("Note: SATA/NVMe drive RGB is rarely exposed in sysfs; external controllers/OpenRGB/SMBus may be required.".to_string());
        }
        Domain::Firmware => {
            let acpi_dir = Path::new("/sys/firmware/acpi");
            if acpi_dir.exists() {
                scan_directory(acpi_dir, domain, "ACPI platform_profile".to_string(), &mut entries, &mut seen);
            }
            if let Ok(dir) = fs::read_dir("/sys/class/powercap") {
                let mut zones: Vec<_> = dir.flatten().collect();
                zones.sort_by_key(|e| e.file_name());
                for zone in zones {
                    if !zone.path().is_dir() {
                        continue;
                    }
                    let zone_name = read_file(&zone.path().join("name"))
                        .unwrap_or_else(|| zone.file_name().to_string_lossy().to_string());
                    scan_directory(&zone.path(), domain, format!("powercap {zone_name}"), &mut entries, &mut seen);
                }
            }
            let daemons = detected_power_daemons();
            if !daemons.is_empty() {
                notes.push(format!("Active external managers: {}", daemons.join(", ")));
            }
        }
    }

    DomainSnapshot {
        domain,
        entries,
        notes,
        policy_drift,
    }
}

pub fn collect_exposure_snapshot() -> ExposureSnapshot {
    let domains = [
        Domain::Cpu,
        Domain::Battery,
        Domain::FansAndSensors,
        Domain::StoragePower,
        Domain::UsbPower,
        Domain::Gpu,
        Domain::Rgb,
        Domain::Firmware,
    ]
    .into_iter()
    .map(scan_domain)
    .collect();

    ExposureSnapshot {
        version: VERSION,
        platform: platform_profile(),
        domains,
    }
}

pub fn sys_val(path: &str) -> String {
    system_value(path)
}
