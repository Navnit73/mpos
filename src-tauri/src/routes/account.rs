//! /api/account/{profile,security,activity} and DELETE /api/user/account (port of legacy account routes).
//! Billing/subscription endpoints are cut features.
use crate::api::*;
use crate::{audit, auth, db, util};
use rusqlite::{params, types::ToSql, Connection, OptionalExtension};
use serde_json::{json, Value};

const CURRENCIES: &str = include_str!("../../../src/lib/currency.ts");
const USER_COLS: &str = "_id, name, email, role, role_id, phone, job_title, language_preference, timezone, profile_image, currency_preference, password_changed_at, created_at, updated_at";

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    match (req.method.as_str(), segs.as_slice()) {
        ("GET", ["account", "profile"]) => Some(profile_get(conn, req)),
        ("PUT", ["account", "profile"]) => Some(profile_put(conn, req)),
        ("PATCH", ["account", "profile"]) => Some(profile_patch(conn, req)),
        ("PUT", ["account", "security"]) => Some(security(conn, req)),
        ("GET", ["account", "activity"]) => Some(activity(conn, req)),
        ("DELETE", ["user", "account"]) => Some(delete_account(conn, req)),
        _ => None,
    }
}

/// `c` must be a bare 3-letter code: without this check, text like `INR", name: "x` would match inside the catalogue source.
pub fn supported_currency(c: &str) -> bool {
    c.len() == 3 && c.bytes().all(|b| b.is_ascii_uppercase()) && (CURRENCIES.contains(&format!("code: \"{c}\"")) || CURRENCIES.contains(&format!("code: '{c}'")))
}

fn tenant(conn: &Connection) -> rusqlite::Result<Value> {
    Ok(db::query_one(
        conn,
        "SELECT 'local' AS _id, 'local' AS id, business_name, country, currency, timezone, address, status, created_at, updated_at FROM store WHERE id='local'",
        &[],
    )?
    .unwrap_or(Value::Null))
}

fn profile_get(conn: &Connection, req: &Req) -> ApiResult {
    let me = req.user()?;
    let Some(user) = db::query_one(conn, &format!("SELECT {USER_COLS} FROM users WHERE _id=?"), &[&me.id])? else {
        return Err(ApiError::not_found("User not found"));
    };
    ok(json!({ "user": user, "tenant": tenant(conn)? }))
}

/// Optional string field: Ok(None) when absent, Err(()) when present but not a string.
fn opt_str(v: &Value, k: &str) -> Result<Option<String>, ()> {
    match v.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(()),
    }
}

fn profile_put(conn: &mut Connection, req: &Req) -> ApiResult {
    let me = req.user()?;
    let Some(user_db) = db::query_one(conn, "SELECT name, phone, job_title, role FROM users WHERE _id=?", &[&me.id])? else {
        return Err(ApiError::not_found("User not found"));
    };
    let now = util::now_iso();
    if let Some(u) = req.body.get("user").filter(|v| !v.is_null() && v.as_bool() != Some(false)) {
        let mut issues = vec![];
        let name = u.get("name").and_then(|v| v.as_str()).unwrap_or("");
        if name.chars().count() < 2 {
            issues.push("name: Name must be at least 2 characters".to_string());
        }
        let mut opt = |k: &str| match opt_str(u, k) {
            Ok(v) => v,
            Err(()) => {
                issues.push(format!("{k}: Invalid input: expected string"));
                None
            }
        };
        let (phone, job, lang, tz) = (opt("phone"), opt("job_title"), opt("language_preference"), opt("timezone"));
        if !issues.is_empty() {
            return Err(ApiError::validation(issues.join(", ")));
        }
        // COALESCE: fields the client omitted keep their value (Mongo $set only touched sent keys)
        conn.execute(
            "UPDATE users SET name=?, phone=COALESCE(?,phone), job_title=COALESCE(?,job_title), language_preference=COALESCE(?,language_preference), timezone=COALESCE(?,timezone), updated_at=? WHERE _id=?",
            params![name, phone, job, lang, tz, now, me.id],
        )?;
        audit::log(
            conn, req, "PROFILE_UPDATED", "ACCOUNT",
            Some(&json!({ "name": user_db["name"], "phone": user_db["phone"], "job_title": user_db["job_title"] })),
            Some(&json!({ "name": name, "phone": phone, "job_title": job, "language_preference": lang, "timezone": tz })),
        );
    }
    let mut updated = Value::Null;
    if let Some(t) = req.body.get("tenant").filter(|v| !v.is_null() && v.as_bool() != Some(false)) {
        if !(me.is_owner() || user_db["role"] == "OWNER") {
            return Err(ApiError::new(403, "Forbidden: Only store owners can update business details"));
        }
        let mut issues = vec![];
        let bn = t.get("business_name").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
        if bn.chars().count() < 2 {
            issues.push("business_name: Business name is required".to_string());
        }
        let country = opt_str(t, "country").unwrap_or_else(|_| {
            issues.push("country: Invalid input: expected string".into());
            None
        });
        let currency = opt_str(t, "currency").unwrap_or_else(|_| {
            issues.push("currency: Invalid input: expected string".into());
            None
        });
        let currency = currency.map(|c| c.trim().to_uppercase());
        if matches!(&currency, Some(c) if !supported_currency(c)) {
            issues.push("currency: Unsupported currency".into());
        }
        let timezone = opt_str(t, "timezone").unwrap_or_else(|_| {
            issues.push("timezone: Invalid input: expected string".into());
            None
        });
        if matches!(&timezone, Some(z) if z.parse::<chrono_tz::Tz>().is_err()) {
            issues.push("timezone: Invalid timezone".into());
        }
        let address = opt_str(t, "address").unwrap_or_else(|_| {
            issues.push("address: Invalid input: expected string".into());
            None
        });
        if matches!(&address, Some(a) if a.chars().count() > 500) {
            issues.push("address: Too big: expected string to have <=500 characters".into());
        }
        if !issues.is_empty() {
            return Err(ApiError::validation(issues.join(", ")));
        }
        let old = tenant(conn)?;
        conn.execute(
            "UPDATE store SET business_name=?, country=COALESCE(?,country), currency=COALESCE(?,currency), timezone=COALESCE(?,timezone), address=COALESCE(?,address), updated_at=? WHERE id='local'",
            params![bn, country, currency, timezone, address, now],
        )?;
        updated = tenant(conn)?;
        audit::log(
            conn, req, "BUSINESS_DETAILS_UPDATED", "SETTINGS",
            Some(&json!({ "business_name": old["business_name"], "currency": old["currency"], "country": old["country"] })),
            Some(&json!({ "business_name": bn, "country": country, "currency": currency, "timezone": timezone, "address": address })),
        );
    }
    ok(json!({ "message": "Profile updated successfully", "tenant": updated }))
}

fn profile_patch(conn: &mut Connection, req: &Req) -> ApiResult {
    let me = req.user()?;
    let Some(currency) = req.body.get("currency").and_then(|v| v.as_str()).map(|s| s.trim().to_uppercase()).filter(|s| !s.is_empty()) else {
        return Err(ApiError::bad_request("Currency code is required"));
    };
    if !supported_currency(&currency) {
        return Err(ApiError::bad_request("Unsupported currency"));
    }
    let role: Option<String> = conn.query_row("SELECT role FROM users WHERE _id=?", [&me.id], |r| r.get(0)).optional()?;
    let Some(role) = role else { return Err(ApiError::not_found("User not found")) };
    if role != "OWNER" {
        return Err(ApiError::new(403, "Forbidden: Only store owners can change the store currency"));
    }
    let now = util::now_iso();
    let tx = conn.transaction()?;
    tx.execute("UPDATE store SET currency=?, updated_at=? WHERE id='local'", params![currency, now])?;
    tx.execute("UPDATE users SET currency_preference=?, updated_at=? WHERE _id=?", params![currency, now, me.id])?;
    tx.commit()?;
    ok(json!({ "message": "Currency updated successfully", "currency": currency }))
}

fn security(conn: &mut Connection, req: &Req) -> ApiResult {
    let me = req.user()?;
    let cur = req.body.get("currentPassword").and_then(|v| v.as_str());
    let new = req.body.get("newPassword").and_then(|v| v.as_str());
    let (Some(cur), Some(new)) = (cur, new) else {
        return Err(ApiError::bad_request("Password must be at least 8 characters long"));
    };
    if cur.is_empty() || new.chars().count() < 8 {
        return Err(ApiError::bad_request("Password must be at least 8 characters long"));
    }
    if cur == new {
        return Err(ApiError::bad_request("New password must be different from current password"));
    }
    let hash: Option<String> = conn.query_row("SELECT password_hash FROM users WHERE _id=?", [&me.id], |r| r.get(0)).optional()?;
    let Some(hash) = hash else { return Err(ApiError::not_found("User not found")) };
    if !auth::verify_password(cur, &hash) {
        return Err(ApiError::bad_request("Incorrect current password"));
    }
    let now = util::now_iso();
    conn.execute("UPDATE users SET password_hash=?, password_changed_at=?, updated_at=? WHERE _id=?", params![auth::hash_password(new), now, now, me.id])?;
    auth::revoke_user_sessions(conn, &me.id, Some(&me.token));
    audit::log(conn, req, "PASSWORD_CHANGED", "SECURITY", None, None);
    ok(json!({ "message": "Password updated successfully" }))
}

fn int_param(req: &Req, k: &str, fallback: i64) -> i64 {
    req.q(k).and_then(|s| s.trim().parse().ok()).unwrap_or(fallback)
}

fn activity(conn: &Connection, req: &Req) -> ApiResult {
    req.require_any(&[("SETTINGS", "VIEW"), ("AUDIT_LOGS", "VIEW")])?;
    let page = int_param(req, "page", 1).clamp(1, 500);
    let limit = int_param(req, "limit", 20).clamp(1, 100);
    let mut wh: Vec<String> = vec![];
    let mut args: Vec<Box<dyn ToSql>> = vec![];
    if let Some(a) = req.q("action").filter(|a| !a.is_empty() && *a != "ALL") {
        wh.push("action LIKE ? ESCAPE '\\'".into());
        args.push(Box::new(format!("%{}%", util::escape_like(a))));
    }
    if let Some(m) = req.q("module").filter(|m| !m.is_empty() && *m != "ALL") {
        wh.push("module = ?".into());
        args.push(Box::new(m.to_string()));
    }
    if let Some(s) = req.q("search").map(str::trim).filter(|s| !s.is_empty()) {
        let like = format!("%{}%", util::escape_like(s));
        wh.push(
            "(action LIKE ?1 ESCAPE '\\' OR module LIKE ?1 ESCAPE '\\' OR ip LIKE ?1 ESCAPE '\\' OR browser LIKE ?1 ESCAPE '\\' OR user_id IN \
             (SELECT _id FROM users WHERE name LIKE ?1 ESCAPE '\\' OR email LIKE ?1 ESCAPE '\\' LIMIT 200))"
                .replace("?1", "?"),
        );
        // `?1` reused 6 times: positional binds need one arg each
        for _ in 0..6 {
            args.push(Box::new(like.clone()));
        }
    }
    let where_sql = if wh.is_empty() { String::new() } else { format!("WHERE {}", wh.join(" AND ")) };
    let refs: Vec<&dyn ToSql> = args.iter().map(|b| b.as_ref()).collect();
    let total = db::count(conn, &format!("SELECT count(*) FROM audit_logs {where_sql}"), &refs)?;
    let mut all = refs.clone();
    let (lim, off) = (limit, (page - 1) * limit);
    all.push(&lim);
    all.push(&off);
    let mut rows = db::query_all(
        conn,
        &format!("SELECT _id, user_id, action, module, before, after, ip, browser, timestamp FROM audit_logs {where_sql} ORDER BY timestamp DESC, _id DESC LIMIT ? OFFSET ?"),
        &all,
    )?;
    for r in rows.iter_mut() {
        db::fix_row(r, &[], &["before", "after"]);
        let uid = r["user_id"].as_str().map(String::from);
        let info = match &uid {
            Some(u) => db::query_one(conn, "SELECT _id, name, email, role, created_at, updated_at FROM users WHERE _id=?", &[u])?,
            None => None,
        };
        r["effective_user_id"] = json!(uid);
        r["user_info"] = info.unwrap_or(Value::Null);
    }
    ok(json!({ "logs": rows, "total": total, "page": page, "pages": (total + limit - 1) / limit }))
}

/// Staff: removes just their own user. Owner: wipes the whole store and returns to first-run state.
fn delete_account(conn: &mut Connection, req: &Req) -> ApiResult {
    let me = req.user()?;
    let Some(password) = req.body.get("password").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
        return Err(ApiError::bad_request("Password is required to confirm deletion"));
    };
    let row: Option<(String, String)> =
        conn.query_row("SELECT password_hash, role FROM users WHERE _id=?", [&me.id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let Some((hash, role)) = row else { return Err(ApiError::not_found("User not found")) };
    if !auth::verify_password(password, &hash) {
        return Err(ApiError::new(403, "Incorrect password"));
    }
    if role == "OWNER" {
        let tx = conn.transaction()?;
        // children before parents (foreign keys are enforced)
        for t in [
            "sale_items", "sales", "stock_movements", "batches", "products", "customers", "suppliers", "categories",
            "manufacturers", "counters", "audit_logs", "sessions", "users", "roles",
        ] {
            tx.execute(&format!("DELETE FROM {t}"), [])?;
        }
        tx.execute("DELETE FROM app_meta WHERE key='recovery_key_hash'", [])?;
        tx.execute(
            "UPDATE store SET business_name=NULL, country=NULL, currency=NULL, timezone=NULL, address=NULL, status='PENDING', updated_at=? WHERE id='local'",
            [util::now_iso()],
        )?;
        tx.commit()?;
    } else {
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM sessions WHERE user_id=?", [&me.id])?;
        tx.execute("DELETE FROM users WHERE _id=?", [&me.id])?;
        tx.commit()?;
        audit::log(conn, req, "ACCOUNT_DELETED", "ACCOUNT", Some(&json!({ "message": "User account deleted", "role": role })), None);
    }
    ok(json!({ "message": "Account successfully deleted", "signed_out": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(conn: &mut Connection, req: Req) -> ApiResult {
        handle(conn, &req).unwrap()
    }
    fn json_of(r: ApiResult) -> Value {
        let Resp::Json { body, .. } = r.unwrap() else { panic!() };
        body
    }
    fn owner_with_pw(conn: &Connection) -> SessionUser {
        let s = auth::test_session(conn);
        conn.execute("UPDATE users SET password_hash=? WHERE _id=?", params![auth::hash_password("password123"), s.id]).unwrap();
        s
    }

    #[test]
    fn profile_and_tenant() {
        let mut conn = db::test_conn();
        let me = owner_with_pw(&conn);
        let g = json_of(call(&mut conn, Req::new("GET", "/api/account/profile", json!({})).with_session(me.clone())));
        assert!(g["user"].get("password_hash").is_none());
        assert_eq!(g["tenant"]["_id"], "local");
        let mut put = |b: Value| call(&mut conn, Req::new("PUT", "/api/account/profile", b).with_session(me.clone()));
        let e = put(json!({"tenant":{"business_name":"Shop","currency":"XXX"}})).unwrap_err();
        assert_eq!(e.message, "Validation failed: currency: Unsupported currency");
        let r = json_of(put(json!({"user":{"name":"Neo","phone":"123"},"tenant":{"business_name":"Shop","currency":"inr","timezone":"Asia/Kolkata","address":"Main St"}})));
        assert_eq!(r["tenant"]["currency"], "INR");
        assert_eq!(r["tenant"]["address"], "Main St");
        // staff cannot edit business details
        let mut staff = me.clone();
        staff.role = "CUSTOM".into();
        conn.execute("UPDATE users SET role='CUSTOM' WHERE _id=?", [&me.id]).unwrap();
        let e = call(&mut conn, Req::new("PUT", "/api/account/profile", json!({"tenant":{"business_name":"Zed"}})).with_session(staff.clone())).unwrap_err();
        assert_eq!(e.status, 403);
        let e = call(&mut conn, Req::new("PATCH", "/api/account/profile", json!({"currency":"USD"})).with_session(staff)).unwrap_err();
        assert_eq!(e.status, 403);
    }

    #[test]
    fn security_keeps_current_session_and_activity_lists() {
        let mut conn = db::test_conn();
        let me = owner_with_pw(&conn);
        let other = auth::issue_session(&conn, &me.id).unwrap();
        let req = |cur: &str, new: &str| Req::new("PUT", "/api/account/security", json!({"currentPassword":cur,"newPassword":new})).with_session(me.clone());
        assert_eq!(call(&mut conn, req("wrong-one", "newpassword1")).unwrap_err().message, "Incorrect current password");
        assert_eq!(call(&mut conn, req("password123", "password123")).unwrap_err().status, 400);
        call(&mut conn, req("password123", "newpassword1")).unwrap();
        assert!(auth::resolve_session(&conn, &other).is_none());
        assert!(auth::resolve_session(&conn, &me.token).is_some());
        let a = json_of(call(&mut conn, Req::new("GET", "/api/account/activity", json!({})).with_session(me.clone()).with_query("module", "SECURITY")));
        assert_eq!(a["total"], 1);
        assert_eq!(a["logs"][0]["action"], "PASSWORD_CHANGED");
        assert_eq!(a["logs"][0]["user_info"]["_id"], json!(me.id));
        let a = json_of(call(&mut conn, Req::new("GET", "/api/account/activity", json!({})).with_session(me).with_query("search", "test owner")));
        assert_eq!(a["total"], 1);
    }

    #[test]
    fn owner_deletion_resets_to_first_run() {
        let mut conn = db::test_conn();
        let me = owner_with_pw(&conn);
        conn.execute("INSERT INTO categories (_id,name,created_at) VALUES ('c1','Cat','n')", []).unwrap();
        conn.execute("INSERT INTO roles (_id,name,permissions,created_at) VALUES ('r1','R','[]','n')", []).unwrap();
        conn.execute("INSERT INTO app_meta (key,value) VALUES ('recovery_key_hash','h')", []).unwrap();
        let mut del = |s: &SessionUser, pw: Value| call(&mut conn, Req::new("DELETE", "/api/user/account", json!({"password":pw})).with_session(s.clone()));
        assert_eq!(del(&me, json!("")).unwrap_err().status, 400);
        assert_eq!(del(&me, json!("nope")).unwrap_err().status, 403);
        let r = json_of(del(&me, json!("password123")));
        assert_eq!(r["message"], "Account successfully deleted");
        for t in ["users", "roles", "sessions", "categories", "audit_logs", "app_meta"] {
            assert_eq!(db::count(&conn, &format!("SELECT count(*) FROM {t}"), &[]).unwrap(), 0, "{t}");
        }
        assert_eq!(auth::store_status(&conn), "PENDING");
    }

    #[test]
    fn staff_deletion_removes_only_self() {
        let mut conn = db::test_conn();
        let owner = owner_with_pw(&conn);
        conn.execute("INSERT INTO users (_id,name,email,password_hash,role,created_at) VALUES ('u2','S','s@s.io',?,'CUSTOM','n')", [auth::hash_password("staffpass1")]).unwrap();
        let staff = auth::resolve_session(&conn, &auth::issue_session(&conn, "u2").unwrap()).unwrap();
        call(&mut conn, Req::new("DELETE", "/api/user/account", json!({"password":"staffpass1"})).with_session(staff)).unwrap();
        assert_eq!(db::count(&conn, "SELECT count(*) FROM users", &[]).unwrap(), 1);
        assert!(auth::resolve_session(&conn, &owner.token).is_some());
    }
}
