//! Plain-text application logging and crash reporting.
//!
//! The log is deliberately human-readable: one timestamped line per event,
//! with no binary framing. `analysis.log` remains the scan/analysis history;
//! `gbonds.log` records what the player itself is doing.
//!
//! A panic hook restores the terminal (leaving the user's shell usable) and
//! writes the panic location, message and a backtrace to the same log file.

use std::fs;
use std::io::IsTerminal;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

use crate::util::{rotate_file, LOG_BACKUPS, LOG_ROTATE_BYTES};

const ERROR: u8 = 0;
const WARN: u8 = 1;
const INFO: u8 = 2;
const DEBUG: u8 = 3;

static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();
static MAX_LEVEL: AtomicU8 = AtomicU8::new(INFO);

pub fn init(path: &Path) {
    let _ = LOG_PATH.set(path.to_path_buf());
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = rotate_file(path, LOG_ROTATE_BYTES, LOG_BACKUPS);
    let level = match std::env::var("GBONDS_LOG_LEVEL")
        .unwrap_or_default()
        .to_lowercase()
        .as_str()
    {
        "error" => ERROR,
        "warn" => WARN,
        "debug" => DEBUG,
        _ => INFO,
    };
    MAX_LEVEL.store(level, Ordering::Relaxed);
    info(
        "app",
        format!(
            "start gbonds {} on {} {} (pid {})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH,
            std::process::id()
        ),
    );
    info("app", format!("log file {}", path.display()));
}

pub fn info(target: &str, message: impl AsRef<str>) {
    write(INFO, target, message.as_ref());
}

pub fn warn(target: &str, message: impl AsRef<str>) {
    write(WARN, target, message.as_ref());
}

pub fn error(target: &str, message: impl AsRef<str>) {
    write(ERROR, target, message.as_ref());
}

#[allow(dead_code)]
pub fn debug(target: &str, message: impl AsRef<str>) {
    write(DEBUG, target, message.as_ref());
}

fn write(level: u8, target: &str, message: &str) {
    if level > MAX_LEVEL.load(Ordering::Relaxed) {
        return;
    }
    let Some(path) = LOG_PATH.get() else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let label = match level {
        ERROR => "ERROR",
        WARN => "WARN ",
        INFO => "INFO ",
        _ => "DEBUG",
    };
    let stamp = chrono::Local::now().format("%Y-%m-%dT%H:%M:%S%.3f%:z");
    let text = if message.contains('\n') {
        format!(
            "{stamp} {label} {target}: {}\n",
            message.replace('\n', "\n    ")
        )
    } else {
        format!("{stamp} {label} {target}: {message}\n")
    };
    // Rotate during long sessions as well; a stat per logged event is cheap
    // compared with the write itself.
    let _ = rotate_file(path, LOG_ROTATE_BYTES, LOG_BACKUPS);
    let _ = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(text.as_bytes()));
}

/// Install a panic hook that logs the crash and gives the terminal back
/// before the default hook prints the panic. This is installed for every
/// command, not only the TUI, because headless scans can panic as well.
pub fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|location| {
                format!(
                    "{}:{}:{}",
                    location.file(),
                    location.line(),
                    location.column()
                )
            })
            .unwrap_or_else(|| "unknown location".to_string());
        let payload = if let Some(message) = info.payload().downcast_ref::<&str>() {
            (*message).to_string()
        } else if let Some(message) = info.payload().downcast_ref::<String>() {
            message.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let backtrace = std::backtrace::Backtrace::force_capture();
        error(
            "panic",
            format!("thread {name} at {location}: {payload}\nbacktrace:\n{backtrace}"),
        );

        // The TUI may have left raw mode, alternate screen, mouse capture and
        // bracketed paste enabled. Restoring here keeps the shell usable even
        // if the panic happened inside rendering. Headless commands write
        // only a plain message.
        if std::io::stdout().is_terminal() {
            use crossterm::event::{DisableBracketedPaste, DisableMouseCapture};
            use crossterm::execute;
            let _ = execute!(
                std::io::stdout(),
                DisableBracketedPaste,
                DisableMouseCapture
            );
            ratatui::restore();
        }
        eprintln!(
            "gbonds: internal error: {payload}\n         logged at {}",
            log_path_label()
        );
        default_hook(info);
    }));
}

fn log_path_label() -> String {
    LOG_PATH
        .get()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| "the gbonds data directory".to_string())
}
