use std::collections::BTreeMap;
use std::fmt::Write as FmtWrite;
use std::sync::OnceLock;

pub mod fs_helpers;
pub mod scanner;

pub const VERSION: &str = "0.28.0-alpha";
pub const CAPABILITY_REFRESH_SECS: u64 = 5;
pub(crate) const TEMP_MIN_MILLIC: i64 = -100_000;
pub(crate) const TEMP_MAX_MILLIC: i64 = 250_000;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Domain {
    Cpu,
    Battery,
    FansAndSensors,
    StoragePower,
    UsbPower,
    Gpu,
    Rgb,
    Firmware,
}

impl Domain {
    pub fn title(self) -> &'static str {
        match self {
            Domain::Cpu => "CPU PERFORMANCE",
            Domain::Battery => "BATTERY AND CHARGING",
            Domain::FansAndSensors => "FANS AND SENSORS",
            Domain::StoragePower => "STORAGE POWER",
            Domain::UsbPower => "USB POWER",
            Domain::Gpu => "GPU BACKENDS",
            Domain::Rgb => "RGB AND LIGHTING",
            Domain::Firmware => "FIRMWARE AND POWERCAP",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Domain::Cpu => "cpu",
            Domain::Battery => "battery",
            Domain::FansAndSensors => "fans_and_sensors",
            Domain::StoragePower => "storage_power",
            Domain::UsbPower => "usb_power",
            Domain::Gpu => "gpu",
            Domain::Rgb => "rgb",
            Domain::Firmware => "firmware",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum EntryKind {
    ControlCandidate,
    Limit,
    Info,
    Unsupported,
    Invalid,
}

impl EntryKind {
    pub fn tag(self) -> &'static str {
        match self {
            EntryKind::ControlCandidate => "CONTROL?",
            EntryKind::Limit => "LIMIT",
            EntryKind::Info => "INFO",
            EntryKind::Unsupported => "UNSUPPORTED",
            EntryKind::Invalid => "INVALID",
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            EntryKind::ControlCandidate => "control_candidate",
            EntryKind::Limit => "limit",
            EntryKind::Info => "info",
            EntryKind::Unsupported => "unsupported",
            EntryKind::Invalid => "invalid",
        }
    }
}

#[derive(Clone)]
pub struct ExposureEntry {
    pub device: String,
    pub path: String,
    pub value: String,
    pub access: String,
    pub constraints: Option<String>,
    pub kind: EntryKind,
}

pub struct PolicyDrift {
    pub count: usize,
    pub governors: BTreeMap<String, usize>,
    pub epp: BTreeMap<String, usize>,
}

pub struct DomainSnapshot {
    pub domain: Domain,
    pub entries: Vec<ExposureEntry>,
    pub notes: Vec<String>,
    pub policy_drift: Option<PolicyDrift>,
}

impl DomainSnapshot {
    pub fn control_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.kind == EntryKind::ControlCandidate)
            .count()
    }

    pub fn has_controls(&self) -> bool {
        self.control_count() > 0
    }
}

pub struct ExposureSnapshot {
    pub version: &'static str,
    pub platform: String,
    pub domains: Vec<DomainSnapshot>,
}

impl ExposureSnapshot {
    pub fn totals(&self) -> (usize, usize) {
        self.domains.iter().fold((0, 0), |(attrs, ctrls), d| {
            (attrs + d.entries.len(), ctrls + d.control_count())
        })
    }

    /// Zero-dependency JSON serialization for CLI export, IPC, or GUI bridges.
    pub fn to_json(&self) -> String {
        let (total_attributes, total_control_candidates) = self.totals();
        let mut out = String::with_capacity(4096);
        out.push_str("{\n");
        let _ = writeln!(out, "  \"version\": {},", json_str(self.version));
        let _ = writeln!(out, "  \"platform\": {},", json_str(&self.platform));
        let _ = writeln!(
            out,
            "  \"totals\": {{ \"attributes\": {total_attributes}, \"control_candidates\": {total_control_candidates} }},"
        );
        out.push_str("  \"domains\": [\n");

        for (di, d) in self.domains.iter().enumerate() {
            out.push_str("    {\n");
            let _ = writeln!(out, "      \"domain\": {},", json_str(d.domain.slug()));
            let _ = writeln!(out, "      \"title\": {},", json_str(d.domain.title()));
            let _ = writeln!(out, "      \"control_count\": {},", d.control_count());

            match &d.policy_drift {
                Some(drift) => {
                    let _ = writeln!(out, "      \"policy_drift\": {{");
                    let _ = writeln!(out, "        \"count\": {},", drift.count);
                    let _ = writeln!(out, "        \"governors\": {},", json_map(&drift.governors));
                    let _ = writeln!(out, "        \"epp\": {}", json_map(&drift.epp));
                    out.push_str("      },\n");
                }
                None => out.push_str("      \"policy_drift\": null,\n"),
            }

            out.push_str("      \"notes\": [");
            for (ni, note) in d.notes.iter().enumerate() {
                if ni > 0 {
                    out.push_str(", ");
                }
                out.push_str(&json_str(note));
            }
            out.push_str("],\n");

            out.push_str("      \"entries\": [\n");
            for (ei, e) in d.entries.iter().enumerate() {
                out.push_str("        {");
                let _ = write!(
                    out,
                    "\"kind\": {}, \"device\": {}, \"path\": {}, \"value\": {}, \"access\": {}, \"constraints\": {}",
                    json_str(e.kind.slug()),
                    json_str(&e.device),
                    json_str(&e.path),
                    json_str(&e.value),
                    json_str(&e.access),
                    e.constraints.as_deref().map(json_str).unwrap_or_else(|| "null".to_string())
                );
                out.push('}');
                if ei + 1 < d.entries.len() {
                    out.push(',');
                }
                out.push('\n');
            }
            out.push_str("      ]\n");
            out.push('}');
            if di + 1 < self.domains.len() {
                out.push(',');
            }
            out.push('\n');
        }

        out.push_str("  ]\n");
        out.push_str("}\n");
        out
    }
}

#[derive(Clone)]
pub struct ControlPlan {
    pub target_path: String,
    pub requested_value: String,
    pub dry_run: bool,
    pub status: &'static str,
    pub reason: String,
}

/// Frontend-agnostic backend trait so a TUI, daemon, or future GUI
/// can consume discovery snapshots and staged control plans without coupling
/// to sysfs/procfs internals.
pub trait HardwareBackend {
    fn snapshot(&self) -> ExposureSnapshot;
    fn plan_setpoint(&self, path: &str, requested_value: &str) -> ControlPlan;
}

pub struct SysfsBackend;

impl HardwareBackend for SysfsBackend {
    fn snapshot(&self) -> ExposureSnapshot {
        scanner::collect_exposure_snapshot()
    }

    fn plan_setpoint(&self, path: &str, requested_value: &str) -> ControlPlan {
        ControlPlan {
            target_path: path.to_string(),
            requested_value: requested_value.to_string(),
            dry_run: true,
            status: "blocked_readonly",
            reason: format!(
                "NEXUS {} is in discovery-only mode; writes are disabled.",
                VERSION
            ),
        }
    }
}

pub fn product_name_cached() -> &'static str {
    static PRODUCT: OnceLock<String> = OnceLock::new();
    PRODUCT
        .get_or_init(|| fs_helpers::system_value("/sys/class/dmi/id/product_name"))
        .as_str()
}

pub fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn json_map(map: &BTreeMap<String, usize>) -> String {
    let mut out = String::from("{");
    for (i, (k, v)) in map.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        let _ = write!(out, "{}: {v}", json_str(k));
    }
    out.push('}');
    out
}
