//! Small shared helpers used by every route module.
use rand::RngCore;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn set_data_dir(p: PathBuf) {
    let _ = DATA_DIR.set(p);
}
/// OS app-data directory holding the database, backups and logs.
pub fn data_dir() -> Option<&'static Path> {
    DATA_DIR.get().map(|p| p.as_path())
}

/// 24-char hex id (ObjectId look-alike) so ids keep the shape the UI already handles.
pub fn new_id() -> String {
    let mut b = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

/// ISO-8601 UTC with milliseconds, same text a JS `Date` serialises to.
pub fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

/// Port of posMath.round2 (JS `Math.round` rounds halves up, i.e. floor(x + 0.5)).
pub fn round2(n: f64) -> f64 {
    (((n + f64::EPSILON) * 100.0) + 0.5).floor() / 100.0
}

/// Today's calendar date (yyyy-MM-dd) in the store's timezone: what "expired" is judged against.
pub fn store_today(conn: &Connection) -> String {
    let tz: Option<String> = conn
        .query_row("SELECT timezone FROM store WHERE id='local'", [], |r| r.get(0))
        .ok()
        .flatten();
    let tz: chrono_tz::Tz = tz.and_then(|t| t.parse().ok()).unwrap_or(chrono_tz::UTC);
    chrono::Utc::now().with_timezone(&tz).format("%Y-%m-%d").to_string()
}

/// A batch with no expiry date never expires.
pub fn is_expired(expiry: Option<&str>, today: &str) -> bool {
    matches!(expiry, Some(e) if !e.trim().is_empty() && e < today)
}

/// Escape for `LIKE ? ESCAPE '\'`.
pub fn escape_like(s: &str) -> String {
    s.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

/// Appends to <data dir>/logs/app.log and returns a correlation id to show the user.
pub fn log_error(context: &str, err: &str) -> String {
    let id = new_id();
    eprintln!("[{id}] {context}: {err}");
    if let Some(dir) = data_dir() {
        let logs = dir.join("logs");
        let _ = std::fs::create_dir_all(&logs);
        use std::io::Write;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(logs.join("app.log")) {
            let _ = writeln!(f, "{} [{id}] {context}: {err}", now_iso());
        }
    }
    id
}
