//! MultiOut — play audio on several outputs at once, with per-device
//! volume and delay.
//!
//! Layers, top to bottom:
//!
//! * `ui`         — the window (egui); OS-agnostic
//! * `controller` — keeps the audio system matching the saved settings
//! * `config`     — the saved settings
//! * `backend`    — the only OS-specific part, behind `AudioBackend`

mod backend;
mod config;
mod controller;
mod ui;

use std::fs::{File, OpenOptions, TryLockError};
use std::process::ExitCode;

const HELP: &str = "\
MultiOut — play audio on several outputs at once

Usage:
  multiout           open the window
  multiout --list    print the audio outputs and exit (changes nothing)
  multiout --help    show this help";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => gui(),
        Some("--list") => list(),
        Some("--help" | "-h") => {
            println!("{HELP}");
            ExitCode::SUCCESS
        }
        Some(other) => {
            eprintln!("multiout: unknown option {other:?}\n\n{HELP}");
            ExitCode::from(2)
        }
    }
}

/// Hold a lock for as long as the window is open. Two instances would
/// both feed the same outputs, so the second one refuses to start.
/// `Ok(None)` means locking is unavailable here; carry on without it.
fn single_instance_lock() -> Result<Option<File>, ()> {
    let dir = dirs::runtime_dir()
        .or_else(dirs::cache_dir)
        .unwrap_or_else(std::env::temp_dir);
    let Ok(file) = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(dir.join("multiout.lock"))
    else {
        return Ok(None);
    };
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Err(()),
        Err(TryLockError::Error(_)) => Ok(None),
    }
}

fn gui() -> ExitCode {
    let Ok(_lock) = single_instance_lock() else {
        eprintln!("multiout: already running");
        return ExitCode::FAILURE;
    };
    let backend = match backend::default_backend() {
        Ok(backend) => backend,
        Err(e) => {
            eprintln!("multiout: {e}");
            return ExitCode::FAILURE;
        }
    };
    match ui::run(backend, config::Config::load()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("multiout: {e}");
            ExitCode::FAILURE
        }
    }
}

fn list() -> ExitCode {
    let result = backend::default_backend().and_then(|mut backend| {
        let snapshot = backend.snapshot()?;
        println!("Audio system: {}", backend.name());
        println!(
            "Group output:  {}",
            if snapshot.group.active { "on" } else { "off" }
        );
        for output in &snapshot.outputs {
            println!(
                "  {:<28} {:>3}%{}  [{}]  {}",
                output.name,
                (output.volume * 100.0).round(),
                if output.muted { " muted" } else { "" },
                output.kind.label(),
                output.id,
            );
        }
        Ok(())
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("multiout: {e}");
            ExitCode::FAILURE
        }
    }
}
