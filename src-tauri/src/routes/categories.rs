//! /api/categories, /api/categories/[id]. The generic CRUD here is shared with manufacturers.rs.
use crate::api::*;
use crate::{audit, db, util};
use rusqlite::Connection;
use serde_json::{json, Value};

/// Describes one "named lookup table" (categories / manufacturers).
pub struct Spec {
    pub seg: &'static str,
    pub table: &'static str,
    /// The single optional text column (description / contact_info).
    pub extra: &'static str,
    pub label: &'static str,
    pub name_max: usize,
    pub create_action: &'static str,
    pub edit_action: &'static str,
}

const SPEC: Spec = Spec {
    seg: "categories",
    table: "categories",
    extra: "description",
    label: "Category",
    name_max: 100,
    create_action: "CREATE_CATEGORY",
    edit_action: "EDIT_CATEGORY",
};

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    handle_entity(conn, req, &SPEC)
}

pub fn js_type(v: Option<&Value>) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::String(_)) => "string",
        Some(Value::Number(_)) => "number",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

pub fn handle_entity(conn: &mut Connection, req: &Req, spec: &Spec) -> Option<ApiResult> {
    let segs = req.segs();
    if segs.first() != Some(&spec.seg) {
        return None;
    }
    match (req.method.as_str(), segs.len()) {
        ("GET", 1) => Some(list(conn, req, spec)),
        ("POST", 1) => Some(create(conn, req, spec)),
        ("PUT", 2) => Some(update(conn, req, spec, segs[1])),
        _ => None,
    }
}

fn list(conn: &Connection, req: &Req, spec: &Spec) -> ApiResult {
    req.require_permission("PRODUCTS", "VIEW")?;
    let rows = db::query_all(conn, &format!("SELECT * FROM {} ORDER BY rowid", spec.table), &[])?;
    ok(Value::Array(rows))
}

/// Port of categorySchema / manufacturerSchema. Returns (trimmed name, optional extra text).
fn validate(spec: &Spec, body: &Value) -> Result<(String, Option<String>), ApiError> {
    let Some(obj) = body.as_object() else {
        return Err(ApiError::validation(format!("Invalid input: expected object, received {}", js_type(Some(body)))));
    };
    let mut errs: Vec<String> = Vec::new();
    let mut name = String::new();
    match obj.get("name") {
        Some(Value::String(s)) => {
            name = s.trim().to_string();
            let n = name.chars().count();
            if n < 2 {
                errs.push(format!("name: {} name is required", spec.label));
            } else if n > spec.name_max {
                errs.push(format!("name: {} name is too long", spec.label));
            }
        }
        other => errs.push(format!("name: Invalid input: expected string, received {}", js_type(other))),
    }
    let mut extra = None;
    match obj.get(spec.extra) {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) => {
            if s.chars().count() > 500 {
                errs.push(format!("{}: Too big: expected string to have <=500 characters", spec.extra));
            }
            extra = Some(s.clone());
        }
        other => errs.push(format!("{}: Invalid input: expected string, received {}", spec.extra, js_type(other))),
    }
    if errs.is_empty() {
        Ok((name, extra))
    } else {
        Err(ApiError::validation(errs.join(", ")))
    }
}

fn name_taken(conn: &Connection, spec: &Spec, name: &str, except: Option<&str>) -> rusqlite::Result<bool> {
    let n = db::count(
        conn,
        &format!("SELECT count(*) FROM {} WHERE name = ?1 COLLATE NOCASE AND _id <> ?2", spec.table),
        &[&name, &except.unwrap_or("")],
    )?;
    Ok(n > 0)
}

fn fetch(conn: &Connection, spec: &Spec, id: &str) -> rusqlite::Result<Option<Value>> {
    db::query_one(conn, &format!("SELECT * FROM {} WHERE _id = ?", spec.table), &[&id])
}

fn create(conn: &mut Connection, req: &Req, spec: &Spec) -> ApiResult {
    req.require_permission("PRODUCTS", "CREATE")?;
    let (name, extra) = validate(spec, &req.body)?;
    if name_taken(conn, spec, &name, None)? {
        return Err(ApiError::bad_request(format!("{} already exists", spec.label)));
    }
    let id = util::new_id();
    conn.execute(
        &format!("INSERT INTO {} (_id, name, {}, created_at) VALUES (?,?,?,?)", spec.table, spec.extra),
        rusqlite::params![id, name, extra, util::now_iso()],
    )
    .map_err(|e| match ApiError::from(e) {
        c if c.status == 409 => ApiError::conflict(format!("{} already exists", spec.label)),
        o => o,
    })?;
    let after = fetch(conn, spec, &id)?;
    audit::log(conn, req, spec.create_action, "PRODUCTS", None, after.as_ref());
    created(json!({ "_id": id, "message": format!("{} created", spec.label) }))
}

fn update(conn: &mut Connection, req: &Req, spec: &Spec, id: &str) -> ApiResult {
    req.require_permission("PRODUCTS", "UPDATE")?;
    if !is_id(id) {
        return Err(ApiError::bad_request(format!("Invalid {} ID", spec.label.to_lowercase())));
    }
    let (name, extra) = validate(spec, &req.body)?;
    if name_taken(conn, spec, &name, Some(id))? {
        return Err(ApiError::bad_request(format!("{} with this name already exists", spec.label)));
    }
    let Some(before) = fetch(conn, spec, id)? else {
        return Err(ApiError::not_found(format!("{} not found", spec.label)));
    };
    conn.execute(
        &format!("UPDATE {} SET name=?, {e}=COALESCE(?, {e}), updated_at=? WHERE _id=?", spec.table, e = spec.extra),
        rusqlite::params![name, extra, util::now_iso(), id],
    )
    .map_err(|e| match ApiError::from(e) {
        c if c.status == 409 => ApiError::conflict(format!("{} with this name already exists", spec.label)),
        o => o,
    })?;
    let after = fetch(conn, spec, id)?;
    audit::log(conn, req, spec.edit_action, "PRODUCTS", Some(&before), after.as_ref());
    ok(json!({ "message": format!("{} updated", spec.label) }))
}

/// ObjectId-style id: 24 hex chars.
pub fn is_id(s: &str) -> bool {
    s.len() == 24 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;

    fn call(conn: &mut Connection, req: Req) -> ApiResult {
        handle(conn, &req).expect("route")
    }
    fn body(r: ApiResult) -> (u16, Value) {
        match r.unwrap() {
            Resp::Json { status, body } => (status, body),
            _ => panic!(),
        }
    }

    #[test]
    fn category_crud_rules() {
        let mut conn = db::test_conn();
        let s = auth::test_session(&conn);
        let post = |n: &str| Req::new("POST", "/api/categories", json!({ "name": n })).with_session(s.clone());

        let (st, b) = body(call(&mut conn, post("  Tablets ")));
        assert_eq!(st, 201);
        let id = b["_id"].as_str().unwrap().to_string();
        assert_eq!(b["message"], "Category created");

        let e = call(&mut conn, post("TABLETS")).unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (400, "Category already exists"));
        let e = call(&mut conn, post("a")).unwrap_err();
        assert_eq!(e.message, "Validation failed: name: Category name is required");

        call(&mut conn, post("Syrups")).unwrap();
        let put = |id: &str, n: &str| Req::new("PUT", &format!("/api/categories/{id}"), json!({ "name": n })).with_session(s.clone());
        let e = call(&mut conn, put(&id, "syrups")).unwrap_err();
        assert_eq!(e.message, "Category with this name already exists");
        let e = call(&mut conn, put("zzz", "Ok name")).unwrap_err();
        assert_eq!(e.message, "Invalid category ID");
        let e = call(&mut conn, put(&"0".repeat(24), "Ok name")).unwrap_err();
        assert_eq!(e.status, 404);
        call(&mut conn, Req::new("PUT", &format!("/api/categories/{id}"), json!({ "name": "Capsules", "description": "Hard shell" })).with_session(s.clone())).unwrap();
        call(&mut conn, put(&id, "Capsules")).unwrap(); // omitted description must not wipe the stored one
        assert_eq!(db::count(&conn, "SELECT count(*) FROM categories WHERE description='Hard shell'", &[]).unwrap(), 1);

        let (_, list) = body(call(&mut conn, Req::new("GET", "/api/categories", json!(null)).with_session(s.clone())));
        assert_eq!(list.as_array().unwrap().len(), 2);
        assert_eq!(list[0]["name"], "Capsules");
        // audit rows written
        assert_eq!(db::count(&conn, "SELECT count(*) FROM audit_logs WHERE module='PRODUCTS'", &[]).unwrap(), 4);
    }

    #[test]
    fn category_requires_auth_and_permission() {
        let mut conn = db::test_conn();
        let e = call(&mut conn, Req::new("GET", "/api/categories", json!(null))).unwrap_err();
        assert_eq!(e.status, 401);
        let mut s = auth::test_session(&conn);
        s.role = "CUSTOM".into();
        s.permissions = vec![];
        let e = call(&mut conn, Req::new("POST", "/api/categories", json!({"name":"Abc"})).with_session(s)).unwrap_err();
        assert_eq!(e.status, 403);
    }
}
