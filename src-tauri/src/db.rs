//! Encrypted SQLite (SQLCipher): key handling, migrations, safety backups and JSON row helpers.
use include_dir::{include_dir, Dir};
use rusqlite::{params_from_iter, types::ToSql, types::ValueRef, Connection};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};

static MIGRATIONS: Dir = include_dir!("$CARGO_MANIFEST_DIR/migrations");
pub const DB_FILE: &str = "medipos.db";

// ---------------------------------------------------------------- key storage
/// 256-bit key, generated once. macOS/Windows keep it in the OS keychain/credential vault;
/// on Linux (no guaranteed secret service) it lives in a 0600 file next to the database.
static LIVE_KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
/// The key the live database is opened with (needed to re-key a restored backup).
pub fn live_key() -> Option<&'static str> {
    LIVE_KEY.get().map(|s| s.as_str())
}

fn is_hex_key(k: &str) -> bool {
    k.len() == 64 && k.bytes().all(|b| b.is_ascii_hexdigit())
}

fn generate_key() -> String {
    use rand::RngCore;
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn db_key(_dir: &Path, db_exists: bool) -> Result<String, String> {
    let entry = keyring::Entry::new("com.medishelf.pos", "database-key").map_err(|e| e.to_string())?;
    match entry.get_password() {
        Ok(k) => Ok(k),
        Err(keyring::Error::NoEntry) if !db_exists => {
            let k = generate_key();
            entry.set_password(&k).map_err(|e| e.to_string())?;
            Ok(k)
        }
        Err(keyring::Error::NoEntry) => Err(
            "The encryption key for this database is missing from the system keychain. Restore from a backup (Account > Backup)."
                .into(),
        ),
        Err(e) => Err(format!("Could not read the encryption key: {e}")),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn db_key(dir: &Path, db_exists: bool) -> Result<String, String> {
    let p = dir.join("db.key");
    if let Ok(k) = std::fs::read_to_string(&p) {
        let k = k.trim().to_string();
        return if is_hex_key(&k) { Ok(k) } else { Err("The encryption key file (db.key) is damaged. Restore from a backup.".into()) };
    }
    if db_exists {
        return Err("The encryption key file (db.key) is missing. Restore from a backup.".into());
    }
    let k = generate_key();
    // Created 0600 from the start (write-then-chmod would leave a window where it is world-readable).
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    use std::io::Write;
    o.open(&p).and_then(|mut f| f.write_all(k.as_bytes()).and_then(|_| f.sync_all())).map_err(|e| e.to_string())?;
    Ok(k)
}

// ---------------------------------------------------------------- open + migrate
fn apply_pragmas(conn: &Connection) -> rusqlite::Result<()> {
    // FULL sync: a sale must survive a power cut. WAL keeps readers/writers from blocking each other.
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=5000;",
    )
}

pub fn open(dir: &Path) -> Result<Connection, String> {
    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let path = dir.join(DB_FILE);
    let existed = path.exists();
    // MEDIPOS_DB_KEY (64 hex chars) overrides the keychain: tests and headless CI only.
    let key = match std::env::var("MEDIPOS_DB_KEY") {
        Ok(k) if is_hex_key(&k) => k,
        _ => db_key(dir, existed)?,
    };
    let _ = LIVE_KEY.set(key.clone());
    let conn = Connection::open(&path).map_err(|e| e.to_string())?;
    conn.execute_batch(&format!("PRAGMA key = \"x'{key}'\";")).map_err(|e| e.to_string())?;
    conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| r.get::<_, i64>(0))
        .map_err(|_| "The database could not be opened (wrong key or corrupted file).".to_string())?;
    apply_pragmas(&conn).map_err(|e| e.to_string())?;
    migrate(&conn, Some((dir, existed))).map_err(|e| format!("Database migration failed: {e}"))?;
    auto_backup(&conn, dir);
    Ok(conn)
}

/// In-memory, unencrypted database with the full schema: for unit tests.
pub fn test_conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    migrate(&conn, None).unwrap();
    conn
}

/// True when this build ships a migration with that file name (used to refuse backups from a newer app version).
pub fn known_migration(name: &str) -> bool {
    MIGRATIONS.files().any(|f| f.path().file_name().map_or(false, |n| n == name))
}

/// Forward-only migrations from `migrations/*.sql`, applied in filename order, each in a transaction.
/// Before applying anything to an existing database the file is copied to `backups/`.
pub fn migrate(conn: &Connection, backup_to: Option<(&Path, bool)>) -> rusqlite::Result<()> {
    conn.execute_batch("CREATE TABLE IF NOT EXISTS schema_migrations (name TEXT PRIMARY KEY, applied_at TEXT NOT NULL);")?;
    let mut files: Vec<_> = MIGRATIONS.files().filter(|f| f.path().extension().map_or(false, |e| e == "sql")).collect();
    files.sort_by_key(|f| f.path().to_owned());
    let mut pending = Vec::new();
    for f in files {
        let name = f.path().file_name().unwrap().to_string_lossy().to_string();
        let done: bool = conn.query_row("SELECT count(*) FROM schema_migrations WHERE name=?", [&name], |r| r.get::<_, i64>(0))? > 0;
        if !done {
            pending.push((name, f.contents_utf8().unwrap_or("").to_string()));
        }
    }
    if pending.is_empty() {
        return Ok(());
    }
    if let Some((dir, true)) = backup_to {
        if let Err(e) = file_backup(conn, dir, "pre-migrate", 10) {
            crate::util::log_error("migrate", &format!("pre-migration backup failed: {e}"));
        }
    }
    for (name, sql) in pending {
        conn.execute_batch("BEGIN IMMEDIATE")?;
        let r = conn
            .execute_batch(&sql)
            .and_then(|_| conn.execute("INSERT INTO schema_migrations (name, applied_at) VALUES (?, ?)", [&name, &crate::util::now_iso()]).map(|_| ()));
        match r {
            Ok(_) => conn.execute_batch("COMMIT")?,
            Err(e) => {
                let _ = conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- local safety backups
/// Copies the (still encrypted) database file into `<dir>/backups/<prefix>-<timestamp>.db`, keeping the newest `keep`.
pub fn file_backup(conn: &Connection, dir: &Path, prefix: &str, keep: usize) -> Result<PathBuf, String> {
    let _ = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
    let bdir = dir.join("backups");
    std::fs::create_dir_all(&bdir).map_err(|e| e.to_string())?;
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let dest = bdir.join(format!("{prefix}-{stamp}.db"));
    std::fs::copy(dir.join(DB_FILE), &dest).map_err(|e| e.to_string())?;
    let mut mine: Vec<_> = std::fs::read_dir(&bdir)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .collect();
    mine.sort_by_key(|e| e.file_name());
    while mine.len() > keep {
        let old = mine.remove(0);
        let _ = std::fs::remove_file(old.path());
    }
    Ok(dest)
}

/// Daily automatic backup, taken at startup when the newest one is over 24h old.
fn auto_backup(conn: &Connection, dir: &Path) {
    let fresh = std::fs::read_dir(dir.join("backups")).ok().map_or(false, |rd| {
        rd.flatten().any(|e| {
            e.file_name().to_string_lossy().starts_with("auto-")
                && e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).map_or(false, |a| a.as_secs() < 86_400)
        })
    });
    if !fresh {
        let _ = file_backup(conn, dir, "auto", 7);
    }
}

// ---------------------------------------------------------------- JSON row helpers
fn value_to_json(v: ValueRef) -> Value {
    match v {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => json!(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f).map(Value::Number).unwrap_or(Value::Null),
        ValueRef::Text(t) => Value::String(String::from_utf8_lossy(t).to_string()),
        ValueRef::Blob(b) => Value::String(hex::encode(b)),
    }
}

/// Runs a query and returns each row as a JSON object keyed by column name (use `AS` aliases for the shape you want).
pub fn query_all(conn: &Connection, sql: &str, params: &[&dyn ToSql]) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = conn.prepare(sql)?;
    let cols: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
    let mut rows = stmt.query(params_from_iter(params.iter()))?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut m = Map::new();
        for (i, c) in cols.iter().enumerate() {
            m.insert(c.clone(), value_to_json(row.get_ref(i)?));
        }
        out.push(Value::Object(m));
    }
    Ok(out)
}

pub fn query_one(conn: &Connection, sql: &str, params: &[&dyn ToSql]) -> rusqlite::Result<Option<Value>> {
    Ok(query_all(conn, sql, params)?.into_iter().next())
}

/// Turn 0/1 columns into booleans and parse JSON text columns, in place.
pub fn fix_row(row: &mut Value, bools: &[&str], jsons: &[&str]) {
    if let Some(o) = row.as_object_mut() {
        for b in bools {
            if let Some(v) = o.get_mut(*b) {
                if let Some(n) = v.as_i64() {
                    *v = Value::Bool(n != 0);
                }
            }
        }
        for j in jsons {
            if let Some(v) = o.get_mut(*j) {
                if let Some(s) = v.as_str() {
                    *v = serde_json::from_str(s).unwrap_or(Value::Null);
                }
            }
        }
    }
}

pub fn count(conn: &Connection, sql: &str, params: &[&dyn ToSql]) -> rusqlite::Result<i64> {
    conn.query_row(sql, params_from_iter(params.iter()), |r| r.get(0))
}
