//! /api/roles, /api/roles/:id (port of legacy roles routes).
use crate::api::*;
use crate::{audit, db, util};
use rusqlite::{params, Connection};
use serde_json::{json, Value};

const MODULES: [&str; 10] = ["POS", "CUSTOMERS", "PRODUCTS", "INVENTORY", "SALES", "REPORTS", "USERS", "ROLES", "SETTINGS", "AUDIT_LOGS"];
const ACTIONS: [&str; 4] = ["VIEW", "CREATE", "EDIT", "DELETE"];

pub fn is_id(s: &str) -> bool {
    s.len() == 24 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Port of rbac.canGrantPermissions: the caller must already hold every permission (owners hold all).
pub fn can_grant(user: &SessionUser, perms: &Value) -> bool {
    perms.as_array().map_or(true, |a| {
        a.iter().all(|p| user.has(p["module"].as_str().unwrap_or(""), p["action"].as_str().unwrap_or("")))
    })
}

/// Parsed permissions of a role, `[]` when the role is gone.
pub fn role_permissions(conn: &Connection, role_id: &str) -> Value {
    let s: Option<String> = conn.query_row("SELECT permissions FROM roles WHERE _id=?", [role_id], |r| r.get(0)).ok();
    s.and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_else(|| json!([]))
}

struct RoleInput {
    name: String,
    description: Option<String>,
    permissions: Value,
}

fn parse_role(body: &Value) -> Result<RoleInput, ApiError> {
    let mut issues: Vec<String> = vec![];
    let name = body.get("name").and_then(|v| v.as_str()).map(|s| s.trim().to_string()).unwrap_or_default();
    if name.chars().count() < 2 {
        issues.push("name: Role name is required".into());
    } else if name.chars().count() > 60 {
        issues.push("name: Role name is too long".into());
    }
    let description = match body.get("description") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.chars().count() <= 300 => Some(s.clone()),
        Some(Value::String(_)) => {
            issues.push("description: Too big: expected string to have <=300 characters".into());
            None
        }
        Some(_) => {
            issues.push("description: Invalid input: expected string".into());
            None
        }
    };
    let mut perms = vec![];
    match body.get("permissions") {
        None | Some(Value::Null) => {}
        Some(Value::Array(a)) => {
            for (i, p) in a.iter().enumerate() {
                let m = p.get("module").and_then(|v| v.as_str()).unwrap_or("");
                let ac = p.get("action").and_then(|v| v.as_str()).unwrap_or("");
                if !MODULES.contains(&m) {
                    issues.push(format!("permissions.{i}.module: Invalid option"));
                }
                if !ACTIONS.contains(&ac) {
                    issues.push(format!("permissions.{i}.action: Invalid option"));
                }
                perms.push(json!({ "module": m, "action": ac }));
            }
        }
        Some(_) => issues.push("permissions: Invalid input: expected array".into()),
    }
    if !issues.is_empty() {
        return Err(ApiError::validation(issues.join(", ")));
    }
    Ok(RoleInput { name, description, permissions: Value::Array(perms) })
}

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if segs.first() != Some(&"roles") {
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
    req.require_permission("ROLES", "VIEW")?;
    let mut rows = db::query_all(conn, "SELECT _id, name, description, permissions, created_at, updated_at FROM roles ORDER BY created_at, _id", &[])?;
    rows.iter_mut().for_each(|r| db::fix_row(r, &[], &["permissions"]));
    ok(Value::Array(rows))
}

fn name_taken(conn: &Connection, name: &str, except: &str) -> Result<bool, ApiError> {
    Ok(db::count(conn, "SELECT count(*) FROM roles WHERE name = ? COLLATE NOCASE AND _id <> ?", &[&name, &except])? > 0)
}

fn create(conn: &mut Connection, req: &Req) -> ApiResult {
    let user = req.require_permission("ROLES", "CREATE")?;
    let d = parse_role(&req.body)?;
    if !can_grant(user, &d.permissions) {
        return Err(ApiError::new(403, "You can only grant permissions that you hold yourself."));
    }
    if name_taken(conn, &d.name, "")? {
        return Err(ApiError::bad_request("Role with this name already exists"));
    }
    let id = util::new_id();
    conn.execute(
        "INSERT INTO roles (_id, name, description, permissions, created_at) VALUES (?,?,?,?,?)",
        params![id, d.name, d.description, d.permissions.to_string(), util::now_iso()],
    )?;
    audit::log(conn, req, "ROLE_CREATED", "ROLES", None, Some(&json!({ "roleId": id, "name": d.name, "permissionsCount": d.permissions.as_array().map_or(0, |a| a.len()) })));
    created(json!({ "message": "Role created successfully", "_id": id }))
}

fn update(conn: &mut Connection, req: &Req, id: &str) -> ApiResult {
    let user = req.require_permission("ROLES", "EDIT")?;
    let d = parse_role(&req.body)?;
    if !is_id(id) {
        return Err(ApiError::bad_request("Invalid role ID"));
    }
    let Some(existing) = db::query_one(conn, "SELECT name, permissions FROM roles WHERE _id=?", &[&id])? else {
        return Err(ApiError::not_found("Role not found"));
    };
    if !can_grant(user, &d.permissions) {
        return Err(ApiError::new(403, "You can only grant permissions that you hold yourself."));
    }
    if name_taken(conn, &d.name, id)? {
        return Err(ApiError::bad_request("Role with this name already exists"));
    }
    conn.execute(
        "UPDATE roles SET name=?, description=?, permissions=?, updated_at=? WHERE _id=?",
        params![d.name, d.description, d.permissions.to_string(), util::now_iso(), id],
    )?;
    let old_count = existing["permissions"].as_str().and_then(|s| serde_json::from_str::<Vec<Value>>(s).ok()).map_or(0, |a| a.len());
    audit::log(
        conn, req, "ROLE_UPDATED", "ROLES",
        Some(&json!({ "name": existing["name"], "permissionsCount": old_count })),
        Some(&json!({ "name": d.name, "permissionsCount": d.permissions.as_array().map_or(0, |a| a.len()) })),
    );
    ok(json!({ "message": "Role updated successfully" }))
}

fn delete(conn: &mut Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("ROLES", "DELETE")?;
    if !is_id(id) {
        return Err(ApiError::bad_request("Invalid role ID"));
    }
    let Some(existing) = db::query_one(conn, "SELECT name FROM roles WHERE _id=?", &[&id])? else {
        return Err(ApiError::not_found("Role not found"));
    };
    let name = existing["name"].as_str().unwrap_or("").to_string();
    let assigned = db::count(conn, "SELECT count(*) FROM users WHERE role_id=?", &[&id])?;
    if assigned > 0 {
        return Err(ApiError::bad_request(format!("Cannot delete role '{name}': assigned to {assigned} active staff user(s). Reassign them first.")));
    }
    conn.execute("DELETE FROM roles WHERE _id=?", [id])?;
    audit::log(conn, req, "ROLE_DELETED", "ROLES", Some(&json!({ "roleId": id, "name": name })), None);
    ok(json!({ "message": "Role deleted successfully" }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;

    fn call(conn: &mut Connection, req: Req) -> ApiResult {
        handle(conn, &req).unwrap()
    }
    fn body(r: ApiResult) -> Value {
        match r.unwrap() {
            Resp::Json { body, .. } => body,
            _ => panic!(),
        }
    }

    #[test]
    fn crud_and_guards() {
        let mut conn = db::test_conn();
        let owner = auth::test_session(&conn);
        let perms = json!([{"module":"POS","action":"VIEW"}]);
        let r = body(call(&mut conn, Req::new("POST", "/api/roles", json!({"name":" Cashier ","permissions":perms})).with_session(owner.clone())));
        let id = r["_id"].as_str().unwrap().to_string();
        let list = body(call(&mut conn, Req::new("GET", "/api/roles", json!({})).with_session(owner.clone())));
        assert_eq!(list[0]["name"], "Cashier");
        assert_eq!(list[0]["permissions"][0]["module"], "POS");
        // duplicate (case-insensitive) and validation
        let e = call(&mut conn, Req::new("POST", "/api/roles", json!({"name":"cashier"})).with_session(owner.clone())).unwrap_err();
        assert_eq!(e.status, 400);
        let e = call(&mut conn, Req::new("POST", "/api/roles", json!({"name":"x","permissions":[{"module":"NOPE","action":"VIEW"}]})).with_session(owner.clone())).unwrap_err();
        assert!(e.message.starts_with("Validation failed: name: Role name is required, permissions.0.module"));
        // staff with only ROLES:CREATE cannot grant POS:VIEW they don't hold
        let mut staff = owner.clone();
        staff.role = "CUSTOM".into();
        staff.permissions = vec![Permission { module: "ROLES".into(), action: "CREATE".into() }];
        let e = call(&mut conn, Req::new("POST", "/api/roles", json!({"name":"Other","permissions":[{"module":"POS","action":"VIEW"}]})).with_session(staff.clone())).unwrap_err();
        assert_eq!(e.status, 403);
        let e = call(&mut conn, Req::new("GET", "/api/roles", json!({})).with_session(staff)).unwrap_err();
        assert_eq!(e.status, 403);
        // delete guard
        conn.execute("INSERT INTO users (_id,name,email,password_hash,role,role_id,created_at) VALUES ('u1','A','a@a.io','x','CUSTOM',?,'now')", [&id]).unwrap();
        let e = call(&mut conn, Req::new("DELETE", &format!("/api/roles/{id}"), json!({})).with_session(owner.clone())).unwrap_err();
        assert!(e.message.contains("assigned to 1 active staff user(s)"));
        conn.execute("DELETE FROM users WHERE _id='u1'", []).unwrap();
        call(&mut conn, Req::new("DELETE", &format!("/api/roles/{id}"), json!({})).with_session(owner.clone())).unwrap();
        let e = call(&mut conn, Req::new("PUT", &format!("/api/roles/{id}"), json!({"name":"Zed"})).with_session(owner)).unwrap_err();
        assert_eq!(e.status, 404);
    }
}
