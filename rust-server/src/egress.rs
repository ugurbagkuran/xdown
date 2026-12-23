use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EgressRecord {
    month: String,
    bytes: u64,
}

struct EgressInner {
    downloads_dir: String,
    month: String,
    bytes: u64,
    dirty_bytes: u64,
    last_flush: Instant,
}

fn current_month() -> String {
    Utc::now().format("%Y-%m").to_string()
}

fn egress_file_path(downloads_dir: &str) -> PathBuf {
    Path::new(downloads_dir).join(".xdown-egress.json")
}

fn load_record(downloads_dir: &str) -> (String, u64) {
    let now_month = current_month();
    let path = egress_file_path(downloads_dir);
    if let Ok(content) = std::fs::read_to_string(path) {
        if let Ok(rec) = serde_json::from_str::<EgressRecord>(&content) {
            if rec.month == now_month {
                return (now_month, rec.bytes);
            }
        }
    }
    (now_month, 0)
}

fn save_record(downloads_dir: &str, month: &str, bytes: u64) {
    let _ = std::fs::create_dir_all(downloads_dir);
    let path = egress_file_path(downloads_dir);
    let tmp_path = Path::new(downloads_dir).join(".xdown-egress.json.tmp");
    let rec = EgressRecord {
        month: month.to_string(),
        bytes,
    };
    if let Ok(json) = serde_json::to_string_pretty(&rec) {
        if std::fs::write(&tmp_path, json).is_ok() {
            if std::fs::rename(&tmp_path, &path).is_err() {
                let _ = std::fs::remove_file(&tmp_path);
            }
        }
    }
}

#[derive(Clone)]
pub struct EgressTracker {
    inner: Arc<Mutex<EgressInner>>,
}

impl EgressTracker {
    pub fn new(downloads_dir: String) -> Self {
        let (month, bytes) = load_record(&downloads_dir);
        Self {
            inner: Arc::new(Mutex::new(EgressInner {
                downloads_dir,
                month,
                bytes,
                dirty_bytes: 0,
                last_flush: Instant::now(),
            })),
        }
    }

    pub fn set_downloads_dir(&self, new_dir: String) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        if inner.downloads_dir == new_dir {
            return;
        }
        if inner.dirty_bytes > 0 {
            save_record(&inner.downloads_dir, &inner.month, inner.bytes);
        }
        let (month, bytes) = load_record(&new_dir);
        inner.downloads_dir = new_dir;
        inner.month = month;
        inner.bytes = bytes;
        inner.dirty_bytes = 0;
        inner.last_flush = Instant::now();
    }

    pub fn add_bytes(&self, n: u64) {
        if n == 0 {
            return;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let now_month = current_month();
        if inner.month != now_month {
            inner.month = now_month;
            inner.bytes = 0;
            inner.dirty_bytes = 0;
        }
        inner.bytes = inner.bytes.saturating_add(n);
        inner.dirty_bytes = inner.dirty_bytes.saturating_add(n);
        if inner.dirty_bytes >= 8_388_608 || inner.last_flush.elapsed() >= Duration::from_secs(5) {
            save_record(&inner.downloads_dir, &inner.month, inner.bytes);
            inner.dirty_bytes = 0;
            inner.last_flush = Instant::now();
        }
    }

    pub fn snapshot(&self) -> (String, u64) {
        let Ok(mut inner) = self.inner.lock() else {
            return (current_month(), 0);
        };
        let now_month = current_month();
        if inner.month != now_month {
            inner.month = now_month;
            inner.bytes = 0;
            inner.dirty_bytes = 0;
            save_record(&inner.downloads_dir, &inner.month, 0);
            inner.last_flush = Instant::now();
        } else if inner.dirty_bytes > 0 {
            save_record(&inner.downloads_dir, &inner.month, inner.bytes);
            inner.dirty_bytes = 0;
            inner.last_flush = Instant::now();
        }
        (inner.month.clone(), inner.bytes)
    }

    pub fn reset(&self) -> (String, u64) {
        let now_month = current_month();
        let Ok(mut inner) = self.inner.lock() else {
            return (now_month, 0);
        };
        inner.month = now_month.clone();
        inner.bytes = 0;
        inner.dirty_bytes = 0;
        inner.last_flush = Instant::now();
        save_record(&inner.downloads_dir, &inner.month, 0);
        (now_month, 0)
    }
}
