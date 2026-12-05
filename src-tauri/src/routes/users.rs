//! /api/users, /api/users/:id: staff CRUD (port of legacy users routes; argon2id replaces bcrypt).
use super::roles::{can_grant, is_id, role_permissions};
use crate::api::*;
use crate::{audit, auth, db, util};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

const COLS: &str = "_id, name, email, role, role_id, phone, job_title, language_preference, timezone, profile_image, password_changed_at, created_at, updated_at";

pub fn valid_email(e: &str) -> bool {
    let mut p = e.split('@');
    matches!((p.next(), p.next(), p.next()), (Some(a), Some(b), None) if !a.is_empty() && b.contains('.') && !b.starts_with('.') && !b.ends_with('.') && !e.contains(' '))
}

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if segs.first() != Some(&"users") {
        return None;
    }
    match (req.method.as_str(), segs.len()) {
        ("GET", 1) => Some(list(conn, req)),
        ("POST", 1) => Some(create(conn, req)),
        ("PUT", 2) => Some(update(conn, req, segs[1])),
        ("DELETE", 2) => Some(delete(conn, req, segs[1])),
        _ => None,
    }
}

fn list(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("USERS", "VIEW")?;
    ok(Value::Array(db::query_all(conn, &format!("SELECT {COLS} FROM users ORDER BY created_at, _id"), &[])?))
}

fn email_of(body: &Value) -> String {
    body.get("email").and_then(|v| v.as_str()).map(|s| s.trim().to_lowercase()).unwrap_or_default()
}

/// Non-owners may only manage users whose role grants nothing beyond their own permissions.
fn can_manage(conn: &Connection, caller: &SessionUser, target_role_id: Option<&str>) -> bool {
    if caller.is_owner() {
        return true;
    }
    match target_role_id {
        Some(r) if is_id(r) => can_grant(caller, &role_permissions(conn, r)),
        _ => true,
    }
}

fn create(conn: &mut Connection, req: &Req) -> ApiResult {
    let caller = req.require_permission("USERS", "CREATE")?;
    let name = req.body.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let email = email_of(&req.body);
    let password = req.body.get("password").and_then(|v| v.as_str()).unwrap_or("");
    let role_id = req.body.get("role_id").and_then(|v| v.as_str()).unwrap_or("");
    let mut issues = vec![];
    if name.chars().count() < 2 {
        issues.push("name: Name must be at least 2 characters");
    }
    if !valid_email(&email) {
        issues.push("email: Please enter a valid email address");
    }
    if password.chars().count() < 8 {
        issues.push("password: Password must be at least 8 characters long");
    }
    if !(role_id.len() == 24 && role_id.chars().all(|c| c.is_ascii_hexdigit())) {
        issues.push("role_id: Please select a valid Role");
    }
    if !issues.is_empty() {
        return Err(ApiError::validation(issues.join(", ")));
    }
    let role_id = role_id.to_string();
    let exists: bool = conn.query_row("SELECT 1 FROM roles WHERE _id=?", [&role_id], |_| Ok(())).optional()?.is_some();
    if !exists {
        return Err(ApiError::bad_request("Invalid role selected"));
    }
    if !can_grant(caller, &role_permissions(conn, &role_id)) {
        return Err(ApiError::new(403, "You can't assign a role with more permissions than you have."));
    }
    let dup = || ApiError::bad_request("User already exists with this email");
    if db::count(conn, "SELECT count(*) FROM users WHERE email=?", &[&email])? > 0 {
        return Err(dup());
    }
    let id = util::new_id();
    match conn.execute(
        "INSERT INTO users (_id, name, email, password_hash, role, role_id, created_at) VALUES (?,?,?,?, 'CUSTOM', ?, ?)",
        params![id, name.trim(), email, auth::hash_password(password), role_id, util::now_iso()],
    ) {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(f, _)) if f.code == rusqlite::ErrorCode::ConstraintViolation => return Err(dup()),
        Err(e) => return Err(e.into()),
    }
    audit::log(conn, req, "STAFF_USER_CREATED", "USERS", None, Some(&json!({ "createdUserId": id, "email": email, "role_id": role_id })));
    created(json!({ "message": "User created successfully" }))
}

fn update(conn: &mut Connection, req: &Req, id: &str) -> ApiResult {
    let caller = req.require_permission("USERS", "EDIT")?;
    if !is_id(id) {
        return Err(ApiError::bad_request("Invalid user ID"));
    }
    let name = req.body.get("name").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
    let email = email_of(&req.body);
    let role_id = req.body.get("role_id").and_then(|v| v.as_str()).unwrap_or("");
    let mut issues = vec![];
    if name.chars().count() < 2 {
        issues.push("name: Name must be at least 2 characters");
    }
    if !valid_email(&email) {
        issues.push("email: Valid email address is required");
    }
    if !role_id.is_empty() && !(role_id.len() == 24 && role_id.chars().all(|c| c.is_ascii_hexdigit())) {
        issues.push("role_id: Invalid role selected");
    }
    if !issues.is_empty() {
        return Err(ApiError::validation(issues.join(", ")));
    }
    let Some(target) = db::query_one(conn, "SELECT name, email, role, role_id FROM users WHERE _id=?", &[&id])? else {
        return Err(ApiError::not_found("User not found"));
    };
    let is_owner_caller = caller.is_owner();
    let is_self = caller.id == id;
    let target_role = target["role"].as_str().unwrap_or("");
    let target_role_id = target["role_id"].as_str();
    if target_role == "OWNER" && !is_owner_caller {
        return Err(ApiError::new(403, "Only the store owner can edit the owner account."));
    }
    if !is_owner_caller && !is_self && !can_manage(conn, caller, target_role_id) {
        return Err(ApiError::new(403, "You can't edit a user who has more permissions than you."));
    }
    let old_email = target["email"].as_str().unwrap_or("");
    if email != old_email.to_lowercase() && db::count(conn, "SELECT count(*) FROM users WHERE email=?", &[&email])? > 0 {
        return Err(ApiError::bad_request("Another user already exists with this email"));
    }
    let now = util::now_iso();
    let mut new_hash: Option<String> = None;
    let new_password = req.body.get("password").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
    if !new_password.is_empty() {
        if is_self {
            return Err(ApiError::bad_request("Change your own password under Account → Security."));
        }
        if new_password.chars().count() < 8 {
            return Err(ApiError::bad_request("Password must be at least 8 characters"));
        }
        new_hash = Some(auth::hash_password(new_password));
    }
    let mut new_role: Option<&str> = None;
    if !role_id.is_empty() && target_role != "OWNER" && Some(role_id) != target_role_id {
        if is_self && !is_owner_caller {
            return Err(ApiError::new(403, "You can't change your own role."));
        }
        let exists: bool = conn.query_row("SELECT 1 FROM roles WHERE _id=?", [role_id], |_| Ok(())).optional()?.is_some();
        if !exists {
            return Err(ApiError::bad_request("Selected role not found"));
        }
        if !can_grant(caller, &role_permissions(conn, role_id)) {
            return Err(ApiError::new(403, "You can't assign a role with more permissions than you have."));
        }
        new_role = Some(role_id);
    }
    let before = json!({ "userId": id, "oldName": target["name"], "oldEmail": target["email"] });
    let tx = conn.transaction()?;
    tx.execute("UPDATE users SET name=?, email=?, updated_at=? WHERE _id=?", params![name, email, now, id])?;
    if let Some(h) = &new_hash {
        tx.execute("UPDATE users SET password_hash=?, password_changed_at=? WHERE _id=?", params![h, now, id])?;
    }
    if let Some(r) = new_role {
        tx.execute("UPDATE users SET role_id=? WHERE _id=?", params![r, id])?;
    }
    tx.commit()?;
    if new_hash.is_some() {
        auth::revoke_user_sessions(conn, id, None);
    }
    audit::log(conn, req, "STAFF_USER_UPDATED", "USERS", Some(&before), Some(&json!({ "userId": id, "newName": name, "newEmail": email })));
    ok(json!({ "message": "User updated successfully" }))
}

fn delete(conn: &mut Connection, req: &Req, id: &str) -> ApiResult {
    let caller = req.require_permission("USERS", "DELETE")?;
    if !is_id(id) {
        return Err(ApiError::bad_request("Invalid user ID"));
    }
    if id == caller.id {
        return Err(ApiError::bad_request("You cannot delete your own user account"));
    }
    let Some(target) = db::query_one(conn, "SELECT name, email, role, role_id FROM users WHERE _id=?", &[&id])? else {
        return Err(ApiError::not_found("User not found"));
    };
    if target["role"] == "OWNER" {
        return Err(ApiError::bad_request("Primary store owner cannot be deleted"));
    }
    if !can_manage(conn, caller, target["role_id"].as_str()) {
        return Err(ApiError::new(403, "You can't delete a user who has more permissions than you."));
    }
    conn.execute("DELETE FROM users WHERE _id=? AND role <> 'OWNER'", [id])?; // sessions cascade
    audit::log(conn, req, "STAFF_USER_DELETED", "USERS", Some(&json!({ "userId": id, "email": target["email"], "name": target["name"] })), None);
    ok(json!({ "message": "User deleted successfully" }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(conn: &mut Connection, req: Req) -> ApiResult {
        handle(conn, &req).unwrap()
    }

    #[test]
    fn staff_lifecycle() {
        let mut conn = db::test_conn();
        let owner = auth::test_session(&conn);
        conn.execute("INSERT INTO roles (_id,name,permissions,created_at) VALUES ('aaaaaaaaaaaaaaaaaaaaaaaa','Clerk','[{\"module\":\"POS\",\"action\":\"VIEW\"}]','n')", []).unwrap();
        let rid = "aaaaaaaaaaaaaaaaaaaaaaaa";
        // validation + bad role
        let e = call(&mut conn, Req::new("POST", "/api/users", json!({"name":"A","email":"bad","password":"short","role_id":"x"})).with_session(owner.clone())).unwrap_err();
        assert!(e.message.contains("name:") && e.message.contains("email:") && e.message.contains("password:") && e.message.contains("role_id:"));
        let e = call(&mut conn, Req::new("POST", "/api/users", json!({"name":"Alex","email":"a@b.io","password":"longenough","role_id":"bbbbbbbbbbbbbbbbbbbbbbbb"})).with_session(owner.clone())).unwrap_err();
        assert_eq!(e.message, "Invalid role selected");
        let b = json!({"name":"Alex","email":" Alex@Store.io ","password":"longenough","role_id":rid});
        assert!(matches!(call(&mut conn, Req::new("POST", "/api/users", b.clone()).with_session(owner.clone())).unwrap(), Resp::Json { status: 201, .. }));
        assert_eq!(call(&mut conn, Req::new("POST", "/api/users", b).with_session(owner.clone())).unwrap_err().message, "User already exists with this email");
        let Resp::Json { body: list, .. } = call(&mut conn, Req::new("GET", "/api/users", json!({})).with_session(owner.clone())).unwrap() else { panic!() };
        assert_eq!(list.as_array().unwrap().len(), 2);
        assert!(list.as_array().unwrap().iter().all(|u| u.get("password_hash").is_none()));
        let uid = list.as_array().unwrap().iter().find(|u| u["email"] == "alex@store.io").unwrap()["_id"].as_str().unwrap().to_string();
        // password change revokes the staff user's sessions
        let tok = auth::issue_session(&conn, &uid).unwrap();
        call(&mut conn, Req::new("PUT", &format!("/api/users/{uid}"), json!({"name":"Alex B","email":"alex@store.io","password":"newpassword1","role_id":""})).with_session(owner.clone())).unwrap();
        assert!(auth::resolve_session(&conn, &tok).is_none());
        let h: String = conn.query_row("SELECT password_hash FROM users WHERE _id=?", [&uid], |r| r.get(0)).unwrap();
        assert!(auth::verify_password("newpassword1", &h));
        // owner can't be deleted / self-delete refused / staff lacks permission
        assert_eq!(call(&mut conn, Req::new("DELETE", &format!("/api/users/{}", owner.id), json!({})).with_session(owner.clone())).unwrap_err().status, 400);
        let staff = auth::resolve_session(&conn, &auth::issue_session(&conn, &uid).unwrap()).unwrap();
        assert_eq!(call(&mut conn, Req::new("GET", "/api/users", json!({})).with_session(staff.clone())).unwrap_err().status, 403);
        assert_eq!(call(&mut conn, Req::new("DELETE", &format!("/api/users/{}", owner.id), json!({})).with_session(staff)).unwrap_err().status, 403);
        call(&mut conn, Req::new("DELETE", &format!("/api/users/{uid}"), json!({})).with_session(owner)).unwrap();
        assert_eq!(db::count(&conn, "SELECT count(*) FROM users", &[]).unwrap(), 1);
    }
}
