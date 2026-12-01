//! Progress reporting for long scans, through a small JSON file that another process (the web
//! server) can poll. The file doubles as a cancel switch: deleting it makes the scan stop.

use std::fs;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const INTERVAL: Duration = Duration::from_millis(200);

pub struct Reporter {
    path: Option<PathBuf>,
    last: Instant,
}

impl Reporter {
    /// A reporter that writes to `path`. The file has to exist already (the caller creates it); a
    /// missing file means the job was cancelled before it started, so the process exits.
    pub fn new(path: Option<PathBuf>) -> Self {
        if let Some(p) = &path {
            if !p.exists() {
                std::process::exit(2);
            }
        }
        let mut r = Reporter {
            path,
            last: Instant::now() - INTERVAL,
        };
        r.write("running", "start", 0, 0, "");
        r
    }

    /// Reports `done` out of `total` for a phase. Writes at most a few times per second, and stops
    /// the process when the progress file has been removed.
    pub fn update(&mut self, phase: &str, done: u64, total: u64) {
        if self.path.is_none() || self.last.elapsed() < INTERVAL {
            return;
        }
        self.last = Instant::now();
        if self.path.as_ref().is_some_and(|p| !p.exists()) {
            std::process::exit(2);
        }
        self.write("running", phase, done, total, "");
    }

    pub fn finish(&mut self) {
        self.write("done", "done", 1, 1, "");
    }

    pub fn fail(&mut self, message: &str) {
        self.write("error", "error", 0, 0, message);
    }

    fn write(&mut self, state: &str, phase: &str, done: u64, total: u64, message: &str) {
        let Some(path) = &self.path else { return };
        let body = format!(
            "{{\"state\":\"{state}\",\"phase\":\"{phase}\",\"done\":{done},\"total\":{total},\"message\":{}}}\n",
            crate::json_string(message)
        );
        // Write a sibling and rename it, so a reader never sees half a file.
        let tmp = path.with_extension("tmp");
        if fs::write(&tmp, body).is_ok() {
            let _ = fs::rename(&tmp, path);
        }
    }
}
