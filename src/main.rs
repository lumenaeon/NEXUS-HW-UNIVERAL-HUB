mod backend;
mod tui;

use backend::{HardwareBackend, SysfsBackend};

fn main() {
    let backend = SysfsBackend;

    if std::env::args().any(|arg| arg == "--json") {
        let snap = backend.snapshot();
        print!("{}", snap.to_json());
        return;
    }

    tui::run(&backend);
}
