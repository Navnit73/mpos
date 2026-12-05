//! Local authentication: argon2id passwords, persistent sessions in the encrypted DB, first-run owner setup,
//! recovery-key password reset. Routes: /api/auth/{status,register,login,logout,session,reset-password}.
use crate::api::*;
use crate::{audit, db, util};
use argon2::password_hash::{rand_core::OsRng, PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use rand::RngCore;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

/// A session unused for this long is dead (sliding window), like the 30-day JWT of the original app.
const SESSION_IDLE_DAYS: i64 = 30;
const MAX_FAILURES: u32 = 5;
const FAILURE_WINDOW: Duration = Duration::from_secs(60);

/// Failed-attempt counters per `kind:email` (5 failures per minute, as the original login rate limit).
static FAILURES: OnceLock<Mutex<HashMap<String, (u32, Instant)>>> = OnceLock::new();

fn throttled(key: &str) -> bool {
    let mut m = FAILURES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.retain(|_, (_, t)| t.elapsed() < FAILURE_WINDOW);
    m.get(key).map_or(false, |(n, _)| *n >= MAX_FAILURES)
}

fn note_failure(key: &str) {
    let mut m = FAILURES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    m.entry(key.to_string()).and_modify(|e| e.0 += 1).or_insert((1, Instant::now()));
}

fn clear_failures(key: &str) {
    FAILURES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner()).remove(key);
}

pub fn hash_password(pw: &str) -> String {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default().hash_password(pw.as_bytes(), &salt).expect("argon2 hash").to_string()
}

pub fn verify_password(pw: &str, hash: &str) -> bool {
    PasswordHash::new(hash).map_or(false, |h| Argon2::default().verify_password(pw.as_bytes(), &h).is_ok())
}

fn random_token() -> String {
    let mut b = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

/// Readable one-time key shown at setup: XXXX-XXXX-XXXX-XXXX-XXXX (no look-alike characters).
fn new_recovery_key() -> String {
    const A: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    let groups: Vec<String> = (0..5)
        .map(|_| (0..4).map(|_| A[(rng.next_u32() as usize) % A.len()] as char).collect())
        .collect();
    groups.join("-")
}

pub fn issue_session(conn: &Connection, user_id: &str) -> rusqlite::Result<String> {
    let token = random_token();
    let now = util::now_iso();
    conn.execute("INSERT INTO sessions (token, user_id, created_at, last_seen) VALUES (?,?,?,?)", params![token, user_id, now, now])?;
    Ok(token)
}

/// Ends every session of a user (optionally keeping the current one): call after any password change.
pub fn revoke_user_sessions(conn: &Connection, user_id: &str, except_token: Option<&str>) {
    let _ = conn.execute("DELETE FROM sessions WHERE user_id = ? AND token <> ?", params![user_id, except_token.unwrap_or("")]);
}

pub fn resolve_session(conn: &Connection, token: &str) -> Option<SessionUser> {
    let row = db::query_one(
        conn,
        "SELECT u._id, u.name, u.email, u.role, u.role_id, r.permissions, s.last_seen
         FROM sessions s JOIN users u ON u._id = s.user_id LEFT JOIN roles r ON r._id = u.role_id
         WHERE s.token = ?",
        &[&token],
    )
    .ok()??;
    let idle = row["last_seen"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| chrono::Utc::now().signed_duration_since(t));
    if idle.map_or(false, |d| d > chrono::Duration::days(SESSION_IDLE_DAYS)) {
        let _ = conn.execute("DELETE FROM sessions WHERE token = ?", [token]);
        return None;
    }
    if idle.map_or(true, |d| d > chrono::Duration::hours(1)) {
        let _ = conn.execute("UPDATE sessions SET last_seen = ? WHERE token = ?", params![util::now_iso(), token]);
    }
    let permissions: Vec<Permission> = row["permissions"]
        .as_str()
        .and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok())
        .map(|v| {
            v.iter()
                .filter_map(|p| Some(Permission { module: p["module"].as_str()?.into(), action: p["action"].as_str()?.into() }))
                .collect()
        })
        .unwrap_or_default();
    Some(SessionUser {
        id: row["_id"].as_str()?.into(),
        name: row["name"].as_str()?.into(),
        email: row["email"].as_str()?.into(),
        role: row["role"].as_str()?.into(),
        role_id: row["role_id"].as_str().map(String::from),
        permissions,
        token: token.into(),
    })
}

pub fn store_status(conn: &Connection) -> String {
    conn.query_row("SELECT status FROM store WHERE id='local'", [], |r| r.get::<_, String>(0)).unwrap_or_else(|_| "PENDING".into())
}

fn user_count(conn: &Connection) -> i64 {
    db::count(conn, "SELECT count(*) FROM users", &[]).unwrap_or(0)
}

fn valid_email(e: &str) -> bool {
    let mut p = e.split('@');
    matches!((p.next(), p.next(), p.next()), (Some(a), Some(b), None) if !a.is_empty() && b.contains('.') && !b.starts_with('.') && !b.ends_with('.') && !e.contains(' '))
}

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if segs.first() != Some(&"auth") {
        return None;
    }
    Some(match (req.method.as_str(), segs.get(1).copied()) {
        ("GET", Some("status")) => ok(json!({ "setup_complete": user_count(conn) > 0 })),
        ("POST", Some("register")) => register(conn, req),
        ("POST", Some("login")) => login(conn, req),
        ("POST", Some("logout")) => logout(conn, req),
        ("GET", Some("session")) => session(conn, req),
        ("POST", Some("reset-password")) => reset_password(conn, req),
        _ => Err(ApiError::not_found("Not found")),
    })
}

fn register(conn: &mut Connection, req: &Req) -> ApiResult {
    // One shop per install: only the very first account can be created this way.
    if user_count(conn) > 0 {
        return Err(ApiError::new(403, "This app is already set up. Ask the store owner to create your account."));
    }
    let name = str_field(&req.body, "name").unwrap_or("");
    let email = str_field(&req.body, "email").unwrap_or("").to_lowercase();
    let password = req.body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    if name.chars().count() < 2 {
        return Err(ApiError::validation("name: Name must be at least 2 characters"));
    }
    if !valid_email(&email) {
        return Err(ApiError::validation("email: Please enter a valid email address"));
    }
    if password.chars().count() < 8 {
        return Err(ApiError::validation("password: Password must be at least 8 characters long"));
    }
    let id = util::new_id();
    let now = util::now_iso();
    let recovery = new_recovery_key();
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO users (_id, name, email, password_hash, role, created_at) VALUES (?,?,?,?, 'OWNER', ?)",
        params![id, name, email, hash_password(password), now],
    )?;
    tx.execute("INSERT OR IGNORE INTO store (id, status, created_at) VALUES ('local','PENDING',?)", [&now])?;
    tx.execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES ('recovery_key_hash', ?)", [hash_password(&recovery)])?;
    tx.commit()?;
    audit::log_as(conn, Some(&id), &req.ip, &req.user_agent, "USER_REGISTERED", "AUTH", None, None);
    created(json!({ "message": "User registered successfully", "recovery_key": recovery }))
}

fn login(conn: &mut Connection, req: &Req) -> ApiResult {
    let email = str_field(&req.body, "email").unwrap_or("").to_lowercase();
    let password = req.body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    if email.is_empty() || password.is_empty() {
        return Err(coded(400, "missing_fields", "Email and password are required"));
    }
    let key = format!("login:{email}");
    if throttled(&key) {
        return Err(coded(429, "rate_limited", "Too many login attempts. Please try again in a minute."));
    }
    let row: Option<(String, String)> = conn
        .query_row("SELECT _id, password_hash FROM users WHERE email = ?", [&email], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    // Unknown emails burn the same argon2 time so response time doesn't reveal which accounts exist.
    static DUMMY: OnceLock<String> = OnceLock::new();
    let valid = match &row {
        Some((_, h)) => verify_password(password, h),
        None => {
            verify_password(password, DUMMY.get_or_init(|| hash_password("not-a-real-password")));
            false
        }
    };
    let Some((id, _)) = row.filter(|_| valid) else {
        note_failure(&key);
        return Err(coded(401, "invalid_credentials", "Invalid email or password"));
    };
    clear_failures(&key);
    let cutoff = (chrono::Utc::now() - chrono::Duration::days(SESSION_IDLE_DAYS)).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let _ = conn.execute("DELETE FROM sessions WHERE last_seen < ?", [cutoff]);
    let token = issue_session(conn, &id)?;
    let user = resolve_session(conn, &token).ok_or_else(|| ApiError::internal("login", "session vanished"))?;
    audit::log_as(conn, Some(&id), &req.ip, &req.user_agent, "LOGIN", "AUTH", None, None);
    ok(json!({ "token": token, "user": user.to_json(&store_status(conn)) }))
}

/// Error body carries a machine-readable `code` the login page maps to a message.
fn coded(status: u16, code: &str, message: &str) -> ApiError {
    let mut e = ApiError::new(status, message);
    e.extra = Some(json!({ "code": code }));
    e
}

fn logout(conn: &mut Connection, req: &Req) -> ApiResult {
    if let Some(u) = &req.session {
        conn.execute("DELETE FROM sessions WHERE token = ?", [&u.token])?;
        audit::log(conn, req, "LOGOUT", "AUTH", None, None);
    }
    ok(json!({ "ok": true }))
}

fn session(conn: &mut Connection, req: &Req) -> ApiResult {
    match &req.session {
        Some(u) => ok(json!({ "user": u.to_json(&store_status(conn)) })),
        None => ok(json!({ "user": null })),
    }
}

/// Owner password reset with the recovery key shown at setup. A fresh key is issued on success.
fn reset_password(conn: &mut Connection, req: &Req) -> ApiResult {
    let email = str_field(&req.body, "email").unwrap_or("").to_lowercase();
    let key = str_field(&req.body, "recovery_key").unwrap_or("").to_uppercase();
    let password = req.body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    if password.chars().count() < 8 {
        return Err(ApiError::validation("password: Password must be at least 8 characters long"));
    }
    let bad = || ApiError::bad_request("Invalid email or recovery key");
    let tkey = format!("reset:{email}");
    if throttled(&tkey) {
        return Err(coded(429, "rate_limited", "Too many attempts. Please try again in a minute."));
    }
    let hash: String = conn
        .query_row("SELECT value FROM app_meta WHERE key='recovery_key_hash'", [], |r| r.get(0))
        .optional()?
        .ok_or_else(bad)?;
    let owner: String = conn
        .query_row("SELECT _id FROM users WHERE email = ? AND role = 'OWNER'", [&email], |r| r.get(0))
        .optional()?
        .ok_or_else(bad)?;
    if !verify_password(&key, &hash) {
        note_failure(&tkey);
        return Err(bad());
    }
    clear_failures(&tkey);
    let new_key = new_recovery_key();
    let now = util::now_iso();
    conn.execute("UPDATE users SET password_hash=?, password_changed_at=?, updated_at=? WHERE _id=?", params![hash_password(password), now, now, owner])?;
    conn.execute("INSERT OR REPLACE INTO app_meta (key, value) VALUES ('recovery_key_hash', ?)", [hash_password(&new_key)])?;
    revoke_user_sessions(conn, &owner, None);
    audit::log_as(conn, Some(&owner), &req.ip, &req.user_agent, "PASSWORD_RESET_COMPLETED", "AUTH", None, None);
    ok(json!({ "message": "Password updated", "recovery_key": new_key }))
}

/// Test helper: creates an owner and returns a ready session.
pub fn test_session(conn: &Connection) -> SessionUser {
    let id = util::new_id();
    conn.execute(
        "INSERT INTO users (_id, name, email, password_hash, role, created_at) VALUES (?, 'Test Owner', ?, 'x', 'OWNER', ?)",
        params![id, format!("{id}@test.local"), util::now_iso()],
    )
    .unwrap();
    conn.execute("INSERT OR IGNORE INTO store (id, status, created_at) VALUES ('local','ACTIVE',?)", [util::now_iso()]).unwrap();
    let token = issue_session(conn, &id).unwrap();
    resolve_session(conn, &token).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn register_login_reset_flow() {
        let mut conn = db::test_conn();
        let body = json!({"name":"Asha","email":"Asha@Shop.in","password":"supersecret"});
        let Resp::Json { body: reg, .. } = handle(&mut conn, &Req::new("POST", "/api/auth/register", body)).unwrap().unwrap() else { panic!() };
        let recovery = reg["recovery_key"].as_str().unwrap().to_string();
        // second registration refused
        assert!(handle(&mut conn, &Req::new("POST", "/api/auth/register", json!({"name":"Bo","email":"b@b.io","password":"supersecret"}))).unwrap().is_err());
        // wrong password
        let e = handle(&mut conn, &Req::new("POST", "/api/auth/login", json!({"email":"asha@shop.in","password":"nope"}))).unwrap().unwrap_err();
        assert_eq!(e.status, 401);
        // right password -> token resolves to OWNER
        let Resp::Json { body: l, .. } = handle(&mut conn, &Req::new("POST", "/api/auth/login", json!({"email":"asha@shop.in","password":"supersecret"}))).unwrap().unwrap() else { panic!() };
        let user = resolve_session(&conn, l["token"].as_str().unwrap()).unwrap();
        assert!(user.is_owner());
        // reset with recovery key kills sessions and rotates the key
        let r = handle(&mut conn, &Req::new("POST", "/api/auth/reset-password", json!({"email":"asha@shop.in","recovery_key":recovery,"password":"anotherpass1"}))).unwrap().unwrap();
        assert!(matches!(r, Resp::Json { status: 200, .. }));
        assert!(resolve_session(&conn, &user.token).is_none());
        assert!(handle(&mut conn, &Req::new("POST", "/api/auth/reset-password", json!({"email":"asha@shop.in","recovery_key":recovery,"password":"zzzzzzzz1"}))).unwrap().is_err());
    }

    #[test]
    fn login_is_throttled_and_idle_sessions_expire() {
        let mut conn = db::test_conn();
        handle(&mut conn, &Req::new("POST", "/api/auth/register", json!({"name":"Asha","email":"throttle@shop.in","password":"supersecret"}))).unwrap().unwrap();
        let bad = |c: &mut Connection, e: &str| handle(c, &Req::new("POST", "/api/auth/login", json!({"email":e,"password":"wrong-pass"}))).unwrap().unwrap_err();
        for _ in 0..5 {
            assert_eq!(bad(&mut conn, "throttle@shop.in").status, 401);
        }
        assert_eq!(bad(&mut conn, "throttle@shop.in").status, 429);
        // even the right password is refused while throttled; other emails are unaffected
        let r = handle(&mut conn, &Req::new("POST", "/api/auth/login", json!({"email":"throttle@shop.in","password":"supersecret"}))).unwrap().unwrap_err();
        assert_eq!(r.status, 429);
        assert_eq!(bad(&mut conn, "nobody@shop.in").status, 401);
        // 31 idle days kill a session; an active one gets last_seen refreshed
        let uid: String = conn.query_row("SELECT _id FROM users", [], |r| r.get(0)).unwrap();
        let tok = issue_session(&conn, &uid).unwrap();
        assert!(resolve_session(&conn, &tok).is_some());
        let old = (chrono::Utc::now() - chrono::Duration::days(31)).format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        conn.execute("UPDATE sessions SET last_seen=? WHERE token=?", [&old, &tok]).unwrap();
        assert!(resolve_session(&conn, &tok).is_none());
        assert_eq!(db::count(&conn, "SELECT count(*) FROM sessions WHERE token=?", &[&tok]).unwrap(), 0);
    }
}
