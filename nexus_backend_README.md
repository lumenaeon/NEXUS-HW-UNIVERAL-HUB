# NEXUS (0.28.0-alpha) — Zero-Dependency Backend & TUI

Organized for future GUI / daemon work without pulling in heavy serialization or UI crates:

- `src/backend/mod.rs` — Frontend-agnostic types (`ExposureSnapshot`, `DomainSnapshot`, `ExposureEntry`, `PolicyDrift`, `ControlPlan`), `HardwareBackend` trait, `SysfsBackend`, and zero-dependency JSON serializer (`to_json()`).
- `src/backend/fs_helpers.rs` — Shared sysfs/procfs readers, hwmon/DRM enumeration, MSI Vector 16 HX AI fan guards, and `nvidia-smi` query helper.
- `src/backend/scanner.rs` — Domain scanners (`Cpu`, `Battery`, `FansAndSensors`, `StoragePower`, `UsbPower`, `Gpu`, `Rgb`, `Firmware`), constraint detection, and daemon checks.
- `src/tui/mod.rs` — Terminal raw mode (`stty` RAII guard), PgUp/PgDn + `g`/`G` scrolling, and Pages 1–3 rendering.
- `src/main.rs` — Thin entrypoint supporting `--json` (non-interactive snapshot dump) and default TUI mode.

## Usage
```bash
cargo run -- --json > snapshot.json
cargo run
```
