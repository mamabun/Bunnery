use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static LOG: OnceLock<Mutex<File>> = OnceLock::new();
static START: OnceLock<Instant> = OnceLock::new();

/// Mark the start of the process for startup timing logs.
pub fn mark_start() {
    let _ = START.set(Instant::now());
}

/// Milliseconds since `mark_start`, or 0 when it was not called.
pub fn startup_ms() -> u128 {
    START
        .get()
        .map(|start| start.elapsed().as_millis())
        .unwrap_or(0)
}

/// Start the log file in the app data folder. The log is kept small by trimming it
/// when it grows past 2 MB.
pub fn init() {
    let dir = crate::util::app_data_dir();
    crate::util::ensure_dir(&dir);
    let path = dir.join("bunnery.log");
    if let Ok(meta) = std::fs::metadata(&path)
        && meta.len() > 2 * 1024 * 1024
    {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = LOG.set(Mutex::new(file));
    }
}

fn write(level: &str, msg: &str) {
    let line = format!(
        "{} {:<5} {}\n",
        chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
        level,
        msg
    );
    eprint!("{line}");
    if let Some(log) = LOG.get()
        && let Ok(mut file) = log.lock()
    {
        let _ = file.write_all(line.as_bytes());
    }
}

pub fn info(msg: impl AsRef<str>) {
    write("INFO", msg.as_ref());
}

pub fn warn(msg: impl AsRef<str>) {
    write("WARN", msg.as_ref());
}
