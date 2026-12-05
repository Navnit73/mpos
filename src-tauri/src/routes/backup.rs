//! Owner-only data safety: passphrase-protected backups, restore, and a portable JSON export.
//! /api/backup/{info,create,restore,export}
use crate::api::*;
use crate::{audit, db, util};
use rusqlite::Connection;
use serde_json::{json, Map, Value};
use std::path::Path;

const EXPORT_TABLES: &[&str] = &[
    "store", "roles", "categories", "manufacturers", "products", "suppliers", "customers", "batches",
    "stock_movements", "sales", "sale_items", "audit_logs", "counters",
];

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if segs.first() != Some(&"backup") {
        return None;
    }
    Some((|| {
        req.require_owner()?;
        match (req.method.as_str(), segs.get(1).copied()) {
            ("GET", Some("info")) => info(),
            ("POST", Some("create")) => create(conn, req),
            ("POST", Some("restore")) => restore(conn, req),
            ("POST", Some("export")) => export(conn, req),
            _ => Err(ApiError::not_found("Not found")),
        }
    })())
}

fn info() -> ApiResult {
    let dir = util::data_dir().ok_or_else(|| ApiError::internal("backup", "no data dir"))?;
    let mut backups = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir.join("backups")) {
        for e in rd.flatten() {
            let m = e.metadata().ok();
            backups.push(json!({
                "name": e.file_name().to_string_lossy(),
                "size": m.as_ref().map(|m| m.len()).unwrap_or(0),
                "modified": m.and_then(|m| m.modified().ok()).map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339()),
            }));
        }
    }
    backups.sort_by(|a, b| b["name"].as_str().cmp(&a["name"].as_str()));
    ok(json!({ "data_dir": dir.to_string_lossy(), "database": dir.join(db::DB_FILE).to_string_lossy(), "backups": backups, "app_version": env!("CARGO_PKG_VERSION") }))
}

fn path_and_pass(req: &Req) -> Result<(String, String), ApiError> {
    let path = str_field(&req.body, "path").ok_or_else(|| ApiError::bad_request("A file path is required"))?.to_string();
    let pass = req.body.get("passphrase").and_then(|v| v.as_str()).unwrap_or("").to_string();
    Ok((path, pass))
}

fn key_sql(pass: &str) -> String {
    format!("PRAGMA key = '{}';", pass.replace('\'', "''"))
}

fn create(conn: &Connection, req: &Req) -> ApiResult {
    let (path, pass) = path_and_pass(req)?;
    if pass.chars().count() < 8 {
        return Err(ApiError::validation("passphrase: Use at least 8 characters so the backup is protected"));
    }
    backup_to(conn, &path, &pass).map_err(|e| ApiError::internal("backup.create", &e))?;
    audit::log(conn, req, "BACKUP_CREATED", "BACKUP", None, Some(&json!({ "path": path })));
    ok(json!({ "message": "Backup created", "path": path }))
}

/// Writes an encrypted copy keyed with `pass` (independent of this machine's keychain key).
/// SQLCipher has no online-backup API, so this uses `sqlcipher_export` into an attached, differently-keyed file.
pub fn backup_to(src: &Connection, path: &str, pass: &str) -> Result<(), String> {
    if Path::new(path).exists() {
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    let attach = format!("ATTACH DATABASE '{}' AS bk KEY '{}';", path.replace('\'', "''"), pass.replace('\'', "''"));
    src.execute_batch(&attach).map_err(|e| e.to_string())?;
    let r = src.execute_batch("SELECT sqlcipher_export('bk');");
    let _ = src.execute_batch("DETACH DATABASE bk;");
    r.map_err(|e| e.to_string())
}

/// Opens a backup with its passphrase and re-keys a private copy to the live key, ready to become the database.
fn prepare_restore(backup: &str, pass: &str, dir: &Path) -> Result<std::path::PathBuf, ApiError> {
    let live = db::live_key().ok_or_else(|| ApiError::internal("backup.restore", "no live key"))?;
    let tmp = dir.join("restore-staging.db");
    let _ = std::fs::remove_file(&tmp);
    std::fs::copy(backup, &tmp).map_err(|e| ApiError::internal("backup.restore", &e.to_string()))?;
    let c = Connection::open(&tmp).map_err(|e| ApiError::internal("backup.restore", &e.to_string()))?;
    let wrong = || ApiError::bad_request("Wrong passphrase, or this is not a MediPOS backup.");
    c.execute_batch(&key_sql(pass)).map_err(|_| wrong())?;
    if c.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0)).is_err() {
        drop(c);
        let _ = std::fs::remove_file(&tmp);
        return Err(wrong());
    }
    c.execute_batch(&format!("PRAGMA rekey = \"x'{live}'\";")).map_err(|e| ApiError::internal("backup.restore", &e.to_string()))?;
    drop(c);
    Ok(tmp)
}

fn restore(conn: &mut Connection, req: &Req) -> ApiResult {
    let (path, pass) = path_and_pass(req)?;
    if !Path::new(&path).exists() {
        return Err(ApiError::bad_request("Backup file not found"));
    }
    let dir = util::data_dir().ok_or_else(|| ApiError::internal("backup.restore", "no data dir"))?;
    let staged = prepare_restore(&path, &pass, dir)?;
    // Safety copy of the current data first, so a mistaken restore can itself be undone.
    let _ = db::file_backup(conn, dir, "pre-restore", 5);
    // Release the live file, swap it for the restored one, reopen (runs migrations if the backup is older).
    drop(std::mem::replace(conn, Connection::open_in_memory()?));
    let live = dir.join(db::DB_FILE);
    for ext in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.join(format!("{}{}", db::DB_FILE, ext)));
    }
    let swap = std::fs::rename(&staged, &live).or_else(|_| std::fs::copy(&staged, &live).map(|_| ()));
    let reopened = db::open(dir);
    match (swap, reopened) {
        (Ok(_), Ok(c)) => {
            *conn = c;
            conn.execute("DELETE FROM sessions", [])?;
            ok(json!({ "message": "Backup restored. Please sign in again.", "relogin": true }))
        }
        (_, reopened) => {
            if let Ok(c) = reopened {
                *conn = c;
            }
            Err(ApiError::internal("backup.restore", "could not swap in the restored database"))
        }
    }
}

fn export(conn: &Connection, req: &Req) -> ApiResult {
    let path = str_field(&req.body, "path").ok_or_else(|| ApiError::bad_request("A file path is required"))?;
    let mut tables = Map::new();
    for t in EXPORT_TABLES {
        let rows = db::query_all(conn, &format!("SELECT * FROM {t}"), &[])?;
        tables.insert((*t).into(), Value::Array(rows));
    }
    let users = db::query_all(conn, "SELECT _id, name, email, role, role_id, phone, job_title, created_at FROM users", &[])?;
    tables.insert("users".into(), Value::Array(users));
    let doc = json!({ "app": "MediPOS", "exported_at": util::now_iso(), "tables": tables });
    std::fs::write(path, serde_json::to_vec_pretty(&doc).unwrap()).map_err(|e| ApiError::internal("backup.export", &e.to_string()))?;
    audit::log(conn, req, "DATA_EXPORTED", "BACKUP", None, Some(&json!({ "path": path })));
    ok(json!({ "message": "Export complete", "path": path }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;

    #[test]
    fn backup_and_restore_roundtrip() {
        std::env::set_var("MEDIPOS_DB_KEY", "ab".repeat(32));
        let dir = std::env::temp_dir().join(format!("medipos-test-{}", util::new_id()));
        std::fs::create_dir_all(&dir).unwrap();
        util::set_data_dir(dir.clone());
        let mut live = db::open(&dir).unwrap();
        let owner = auth::test_session(&live);
        live.execute("INSERT INTO categories (_id,name,created_at) VALUES ('c1','Tablets',?)", [util::now_iso()]).unwrap();

        let path = dir.join("b.db").to_string_lossy().to_string();
        backup_to(&live, &path, "correct horse").unwrap();
        // wrong passphrase can't read it
        let bad = Connection::open(&path).unwrap();
        bad.execute_batch(&key_sql("wrong")).unwrap();
        assert!(bad.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0)).is_err());

        // change data after the backup, then restore: the later row must disappear
        live.execute("INSERT INTO categories (_id,name,created_at) VALUES ('c2','Syrups',?)", [util::now_iso()]).unwrap();
        let wrong = Req::new("POST", "/api/backup/restore", json!({"path": path, "passphrase": "nope"})).with_session(owner.clone());
        assert!(handle(&mut live, &wrong).unwrap().is_err());
        let req = Req::new("POST", "/api/backup/restore", json!({"path": path, "passphrase": "correct horse"})).with_session(owner);
        handle(&mut live, &req).unwrap().unwrap();
        let n: i64 = live.query_row("SELECT count(*) FROM categories", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        assert_eq!(live.query_row("SELECT count(*) FROM users", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        drop(live);
        std::fs::remove_dir_all(dir).ok();
    }
}
