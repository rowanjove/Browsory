use std::collections::HashSet;
use sysinfo::{ProcessesToUpdate, System};

pub fn running_process_names() -> HashSet<String> {
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);

    sys.processes()
        .values()
        .map(|proc_| proc_.name().to_string_lossy().to_lowercase())
        .collect()
}

pub fn is_process_running(process_name: &str) -> bool {
    running_process_names().contains(&process_name.to_lowercase())
}
