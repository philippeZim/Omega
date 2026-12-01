// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// mimalloc: faster than the system allocator for the many small allocations (search, file
// lists, collab sync, LSP/JSON traffic).
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn main() {
    // Started by ssh to ask for a password: answer and exit before anything else starts.
    if let Some(code) = ide_lib::askpass_main() {
        std::process::exit(code);
    }
    ide_lib::run()
}
