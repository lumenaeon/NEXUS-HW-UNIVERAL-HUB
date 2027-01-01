use std::collections::BTreeMap;
use std::fmt::Write as FmtWrite;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::backend::fs_helpers::platform_profile;
use crate::backend::scanner::{
    cpu_model, cpu_temperature, fan_summary, graphics_inventory, graphics_summary, memory_summary,
    other_temperatures, scan_rgb_inventory, sensor_inventory, storage_inventory,
};
use crate::backend::{EntryKind, HardwareBackend, CAPABILITY_REFRESH_SECS, VERSION};

const REFRESH_RATE: Duration = Duration::from_secs(1);
const CAPABILITY_REFRESH: Duration = Duration::from_secs(CAPABILITY_REFRESH_SECS);
const LOOP_POLL_SLEEP: Duration = Duration::from_millis(40);
const FALLBACK_ROWS: usize = 24;
const FALLBACK_COLUMNS: usize = 80;

fn terminal_size() -> (usize, usize) {
    let output = Command::new("stty")
        .arg("size")
        .stdin(Stdio::inherit())
        .output();

    if let Ok(output) = output {
        if output.status.success() {
            let size = String::from_utf8_lossy(&output.stdout);
            let mut values = size.split_whitespace();
            if let (Some(rows), Some(cols)) = (values.next(), values.next()) {
                if let (Ok(rows), Ok(cols)) = (rows.parse::<usize>(), cols.parse::<usize>()) {
                    if rows > 0 && cols > 0 {
                        return (rows, cols);
                    }
                }
            }
        }
    }

    (FALLBACK_ROWS, FALLBACK_COLUMNS)
}

fn render_frame(frame: &str, scroll_offset: &mut usize) {
    let (rows, columns) = terminal_size();
    let usable_rows = rows.saturating_sub(1).max(1);
    let usable_columns = columns.saturating_sub(1).max(1);

    let all_lines: Vec<&str> = frame.lines().collect();
    let total_lines = all_lines.len();
    let max_scroll = total_lines.saturating_sub(usable_rows);
    if *scroll_offset > max_scroll {
        *scroll_offset = max_scroll;
    }

    let show_footer = total_lines > usable_rows;
    let body_rows = if show_footer {
        usable_rows.saturating_sub(1).max(1)
    } else {
        usable_rows
    };

    let start = (*scroll_offset).min(total_lines.saturating_sub(body_rows));
    let end = (start + body_rows).min(total_lines);

    let mut buffer = String::with_capacity(frame.len() + 96);
    buffer.push_str("\x1B[2J\x1B[H");

    for (index, line) in all_lines[start..end].iter().enumerate() {
        if index > 0 {
            buffer.push('\n');
        }
        for ch in line.chars().take(usable_columns) {
            buffer.push(ch);
        }
    }

    if show_footer {
        let footer = format!(
            "[lines {}-{} / {} | PgUp/PgDn: page | g/G: top/end]",
            start + 1,
            end,
            total_lines
        );
        buffer.push('\n');
        for ch in footer.chars().take(usable_columns) {
            buffer.push(ch);
        }
    }

    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(buffer.as_bytes());
    let _ = stdout.flush();
}

fn section(out: &mut String, name: &str) {
    let _ = writeln!(out, "\n━━ {name} ━━");
}

fn page_header(out: &mut String, page_name: &str, page_number: usize, extra_hint: &str) {
    let _ = writeln!(out, "NEXUS — HARDWARE CONTROL DASHBOARD");
    let _ = writeln!(
        out,
        "Version: {VERSION}  |  {page_name}  |  Page {page_number}/3"
    );
    if extra_hint.is_empty() {
        let _ = writeln!(out, "1/2/3: switch page  |  q / Ctrl+C: exit");
    } else {
        let _ = writeln!(out, "1/2/3: switch page  |  {extra_hint}  |  q / Ctrl+C: exit");
    }
    let _ = writeln!(out, "==============================================");
}

fn live_page() -> String {
    let mut out = String::new();
    page_header(&mut out, "LIVE OVERVIEW", 1, "");

    let _ = writeln!(out, "SYSTEM  {}", crate::backend::scanner::sys_val("/sys/class/dmi/id/product_name"));
    let _ = writeln!(out, "CPU     {}", cpu_model());

    section(&mut out, "LIVE STATUS");
    let _ = writeln!(out, "Memory:      {}", memory_summary());
    let _ = writeln!(out, "CPU package: {}", cpu_temperature());
    let _ = writeln!(out, "Fans:        {}", fan_summary());

    section(&mut out, "GRAPHICS");
    for line in graphics_summary() {
        let _ = writeln!(out, "{line}");
    }

    section(&mut out, "OTHER TEMPERATURES");
    let temperatures = other_temperatures();
    if temperatures.is_empty() {
        let _ = writeln!(out, "No additional readings available");
    } else {
        for line in temperatures {
            let _ = writeln!(out, "{line}");
        }
    }

    out
}

fn inventory_page() -> String {
    let mut out = String::new();
    page_header(&mut out, "HARDWARE INVENTORY", 2, "");

    section(&mut out, "SYSTEM");
    let _ = writeln!(out, "Manufacturer: {}", crate::backend::scanner::sys_val("/sys/class/dmi/id/sys_vendor"));
    let _ = writeln!(out, "Product:      {}", crate::backend::scanner::sys_val("/sys/class/dmi/id/product_name"));
    let _ = writeln!(out, "BIOS:         {}", crate::backend::scanner::sys_val("/sys/class/dmi/id/bios_version"));
    let _ = writeln!(out, "Platform:     {}", platform_profile());

    section(&mut out, "GRAPHICS DEVICES");
    for line in graphics_inventory() {
        let _ = writeln!(out, "{line}");
    }

    section(&mut out, "STORAGE DEVICES");
    for line in storage_inventory() {
        let _ = writeln!(out, "{line}");
    }

    section(&mut out, "SENSOR CONTROLLERS");
    for line in sensor_inventory() {
        let _ = writeln!(out, "{line}");
    }

    section(&mut out, "RGB AND LIGHTING");
    let rgb_lines = scan_rgb_inventory();
    if rgb_lines.is_empty() {
        let _ = writeln!(out, "No RGB/LED interfaces detected");
    } else {
        for line in rgb_lines {
            let _ = writeln!(out, "{line}");
        }
    }

    out
}

fn format_tally(tally: &BTreeMap<String, usize>) -> String {
    if tally.is_empty() {
        return "n/a".to_string();
    }
    tally
        .iter()
        .map(|(k, v)| format!("{k} ({v})"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn capability_page(backend: &dyn HardwareBackend, controls_only: bool) -> String {
    let snapshot = backend.snapshot();
    let mut out = String::new();
    let mode_label = if controls_only {
        "c: show all"
    } else {
        "c: controls only"
    };
    page_header(&mut out, "CONTROL CAPABILITIES", 3, mode_label);

    let filter_name = if controls_only {
        "CONTROLS ONLY (empty domains hidden)"
    } else {
        "ALL ATTRIBUTES"
    };
    let _ = writeln!(out, "Read-only scan ({filter_name}) | CONTROL? = candidate setpoint");
    let _ = writeln!(out, "Platform profile: {}", snapshot.platform);

    let mut hidden_domains = 0usize;
    for domain_snap in &snapshot.domains {
        let is_gpu_notes = domain_snap.domain == crate::backend::Domain::Gpu && !domain_snap.notes.is_empty();
        if controls_only && !domain_snap.has_controls() && !is_gpu_notes {
            hidden_domains += 1;
            continue;
        }
        if domain_snap.entries.is_empty() && domain_snap.notes.is_empty() {
            hidden_domains += 1;
            continue;
        }

        section(&mut out, domain_snap.domain.title());

        if let Some(d) = &domain_snap.policy_drift {
            let _ = writeln!(
                out,
                "Policies: {} | gov: {} | epp: {}",
                d.count,
                format_tally(&d.governors),
                format_tally(&d.epp)
            );
        }

        if domain_snap.domain == crate::backend::Domain::FansAndSensors && !controls_only {
            let mut counts = BTreeMap::<&str, usize>::new();
            for item in &domain_snap.entries {
                *counts.entry(item.kind.tag()).or_default() += 1;
            }
            let summary = counts
                .iter()
                .map(|(kind, count)| format!("{kind} {count}"))
                .collect::<Vec<_>>()
                .join(" | ");
            if !summary.is_empty() {
                let _ = writeln!(out, "Interface classes: {summary}");
            }
        }

        for item in &domain_snap.entries {
            if controls_only && item.kind != EntryKind::ControlCandidate {
                continue;
            }
            let _ = writeln!(
                out,
                "{} [{}] {} = {} ({}{})",
                item.kind.tag(),
                item.device,
                item.path,
                item.value,
                item.access,
                item.constraints
                    .as_deref()
                    .map(|c| format!("; {c}"))
                    .unwrap_or_default()
            );
        }

        for note in &domain_snap.notes {
            let _ = writeln!(out, "{note}");
        }
    }

    let (total_found, total_controls) = snapshot.totals();
    section(&mut out, "SCAN SUMMARY");
    let _ = writeln!(
        out,
        "Total discovered: {total_found} attributes | {total_controls} CONTROL? candidates | {hidden_domains} domains hidden"
    );
    let _ = writeln!(
        out,
        "Read-only mode: write-bit reflects filesystem mode only; NEXUS performs no writes."
    );
    out
}

struct TerminalMode {
    saved: Option<String>,
}

impl TerminalMode {
    fn enter() -> Self {
        let saved = Command::new("stty")
            .arg("-g")
            .stdin(Stdio::inherit())
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string());

        if saved.is_some() {
            let _ = Command::new("stty")
                .args(["-icanon", "-echo", "-isig", "min", "0", "time", "1"])
                .stdin(Stdio::inherit())
                .status();
        }

        Self { saved }
    }
}

impl Drop for TerminalMode {
    fn drop(&mut self) {
        if let Some(settings) = &self.saved {
            let _ = Command::new("stty")
                .arg(settings)
                .stdin(Stdio::inherit())
                .status();
            let _ = writeln!(io::stdout());
            let _ = io::stdout().flush();
        }
    }
}

fn poll_keyboard(
    page: &mut usize,
    controls_only: &mut bool,
    scroll_offset: &mut usize,
    changed: &mut bool,
) -> bool {
    let mut byte = [0u8; 1];
    loop {
        match io::stdin().read(&mut byte) {
            Ok(0) => return false,
            Ok(_) => match byte[0] {
                b'1' => {
                    if *page != 0 {
                        *page = 0;
                        *scroll_offset = 0;
                        *changed = true;
                    }
                }
                b'2' => {
                    if *page != 1 {
                        *page = 1;
                        *scroll_offset = 0;
                        *changed = true;
                    }
                }
                b'3' => {
                    if *page != 2 {
                        *page = 2;
                        *scroll_offset = 0;
                        *changed = true;
                    }
                }
                b'c' | b'C' if *page == 2 => {
                    *controls_only = !*controls_only;
                    *scroll_offset = 0;
                    *changed = true;
                }
                b'g' => {
                    *scroll_offset = 0;
                    *changed = true;
                }
                b'G' => {
                    *scroll_offset = usize::MAX;
                    *changed = true;
                }
                0x1B => {
                    let mut seq = [0u8; 3];
                    if io::stdin().read(&mut seq[0..1]).ok() == Some(1)
                        && seq[0] == b'['
                        && io::stdin().read(&mut seq[1..2]).ok() == Some(1)
                    {
                        if matches!(seq[1], b'5' | b'6')
                            && io::stdin().read(&mut seq[2..3]).ok() == Some(1)
                            && seq[2] == b'~'
                        {
                            let page_step = terminal_size().0.saturating_sub(3).max(1);
                            if seq[1] == b'5' {
                                *scroll_offset = scroll_offset.saturating_sub(page_step);
                            } else {
                                *scroll_offset = scroll_offset.saturating_add(page_step);
                            }
                            *changed = true;
                        }
                    }
                }
                b'q' | b'Q' | 3 => return true,
                _ => {}
            },
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return false,
        }
    }
}

pub fn run(backend: &dyn HardwareBackend) {
    let _terminal = TerminalMode::enter();
    let mut page = 0usize;
    let mut controls_only = false;
    let mut scroll_offset = 0usize;
    let mut force_render = true;
    let mut last_render = Instant::now();
    let mut capability_cache: Option<(Instant, bool, String)> = None;

    loop {
        let mut changed = false;
        if poll_keyboard(&mut page, &mut controls_only, &mut scroll_offset, &mut changed) {
            break;
        }

        if changed {
            force_render = true;
        }

        if force_render || last_render.elapsed() >= REFRESH_RATE {
            let frame = match page {
                0 => live_page(),
                1 => inventory_page(),
                _ => {
                    let needs_refresh = capability_cache.as_ref().map_or(true, |(ts, mode, _)| {
                        *mode != controls_only || ts.elapsed() >= CAPABILITY_REFRESH
                    });
                    if needs_refresh {
                        capability_cache = Some((
                            Instant::now(),
                            controls_only,
                            capability_page(backend, controls_only),
                        ));
                    }
                    capability_cache
                        .as_ref()
                        .map(|(_, _, cached)| cached.clone())
                        .unwrap_or_default()
                }
            };
            render_frame(&frame, &mut scroll_offset);
            last_render = Instant::now();
            force_render = false;
        }

        thread::sleep(LOOP_POLL_SLEEP);
    }
}
