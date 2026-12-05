//! /api/suppliers, /api/suppliers/[id], /api/suppliers/[id]/history (port of legacy/api/suppliers).
//! Batches link to suppliers by the free-text `batches.supplier` name (or, for old rows, the supplier id).
use super::customers::{opt_email, opt_str};
use crate::api::*;
use crate::{audit, db, util};
use rusqlite::{types::ToSql, Connection};
use serde_json::{json, Value};

fn parse_id(id: &str) -> Result<String, ApiError> {
    if id.len() == 24 && id.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(id.to_ascii_lowercase())
    } else {
        Err(ApiError::bad_request("Invalid supplier ID"))
    }
}

/// name (required) + whichever optional fields the body carried.
fn validate(body: &Value) -> Result<Vec<(&'static str, String)>, ApiError> {
    let mut errs = vec![];
    let mut f: Vec<(&'static str, String)> = vec![];
    let name = opt_str(body, "name", true, 120, "Supplier name is too long", &mut errs);
    match name {
        Some(n) if n.chars().count() >= 2 => f.push(("name", n)),
        _ if !errs.iter().any(|e| e.starts_with("name:")) => errs.push("name: Supplier name is required".into()),
        _ => {}
    }
    if let Some(v) = opt_str(body, "phone", true, 30, "Too big: expected string to have <=30 characters", &mut errs) {
        f.push(("phone", v));
    }
    if let Some(v) = opt_email(body, &mut errs) {
        f.push(("email", v));
    }
    if let Some(v) = opt_str(body, "address", false, 500, "Too big: expected string to have <=500 characters", &mut errs) {
        f.push(("address", v));
    }
    if errs.is_empty() { Ok(f) } else { Err(ApiError::validation(errs.join(", "))) }
}

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if segs.first() != Some(&"suppliers") {
        return None;
    }
    match (req.method.as_str(), segs.len(), segs.get(2).copied()) {
        ("GET", 1, _) => Some(list(conn, req)),
        ("POST", 1, _) => Some(create(conn, req)),
        ("GET", 2, _) => Some(detail(conn, req, segs[1])),
        ("PUT", 2, _) => Some(update(conn, req, segs[1])),
        ("DELETE", 2, _) => Some(delete(conn, req, segs[1])),
        ("GET", 3, Some("history")) => Some(history(conn, req, segs[1])),
        _ => None,
    }
}

fn fetch(conn: &Connection, id: &str) -> rusqlite::Result<Option<Value>> {
    db::query_one(conn, "SELECT * FROM suppliers WHERE _id = ?", &[&id])
}

fn list(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("PRODUCTS", "VIEW")?;
    ok(Value::Array(db::query_all(conn, "SELECT * FROM suppliers ORDER BY name", &[])?))
}

fn name_taken(conn: &Connection, name: &str, except: &str) -> rusqlite::Result<bool> {
    Ok(db::count(conn, "SELECT count(*) FROM suppliers WHERE lower(name) = lower(?) AND _id != ?", &[&name, &except])? > 0)
}

fn create(conn: &mut Connection, req: &Req) -> ApiResult {
    req.require_permission("PRODUCTS", "CREATE")?;
    let f = validate(&req.body)?;
    let name = &f[0].1;
    if name_taken(conn, name, "")? {
        return Err(ApiError::bad_request("Supplier with this name already exists"));
    }
    let id = util::new_id();
    let g = |k: &str| f.iter().find(|(c, _)| *c == k).map(|(_, v)| v.clone());
    conn.execute(
        "INSERT INTO suppliers (_id, name, phone, email, address, created_at) VALUES (?,?,?,?,?,?)",
        rusqlite::params![id, name, g("phone"), g("email"), g("address"), util::now_iso()],
    )
    .map_err(|e| match ApiError::from(e) {
        c if c.status == 409 => ApiError::conflict("Supplier with this name already exists"),
        o => o,
    })?;
    let after = fetch(conn, &id)?;
    audit::log(conn, req, "SUPPLIER_CREATE", "SUPPLIERS", None, after.as_ref());
    created(json!({ "_id": id, "message": "Supplier created" }))
}

fn detail(conn: &Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("PRODUCTS", "VIEW")?;
    let id = parse_id(id)?;
    ok(fetch(conn, &id)?.ok_or_else(|| ApiError::not_found("Supplier not found"))?)
}

fn update(conn: &mut Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("PRODUCTS", "UPDATE")?;
    let id = parse_id(id)?;
    let f = validate(&req.body)?;
    let new_name = f[0].1.clone();
    if name_taken(conn, &new_name, &id)? {
        return Err(ApiError::bad_request("Another supplier with this name already exists"));
    }
    let before = fetch(conn, &id)?.ok_or_else(|| ApiError::not_found("Supplier not found"))?;
    let old_name = before["name"].as_str().unwrap_or("").to_string();
    let tx = conn.transaction()?;
    let now = util::now_iso();
    let mut sets: Vec<String> = f.iter().enumerate().map(|(i, (c, _))| format!("{c} = ?{}", i + 1)).collect();
    sets.push(format!("updated_at = ?{}", f.len() + 1));
    let mut params: Vec<&dyn ToSql> = f.iter().map(|(_, v)| v as &dyn ToSql).collect();
    params.push(&now);
    params.push(&id);
    let sql = format!("UPDATE suppliers SET {} WHERE _id = ?{}", sets.join(", "), params.len());
    tx.execute(&sql, params.as_slice()).map_err(|e| match ApiError::from(e) {
        c if c.status == 409 => ApiError::conflict("Another supplier with this name already exists"),
        o => o,
    })?;
    // Batches snapshot the supplier name: keep them linked on rename.
    if old_name != new_name {
        tx.execute("UPDATE batches SET supplier = ?1, supplier_id = ?3 WHERE supplier = ?2 OR supplier = ?3 OR supplier_id = ?3", rusqlite::params![new_name, old_name, id])?;
    }
    tx.commit()?;
    let after = fetch(conn, &id)?;
    audit::log(conn, req, "SUPPLIER_UPDATE", "SUPPLIERS", Some(&before), after.as_ref());
    ok(json!({ "message": "Supplier updated" }))
}

fn delete(conn: &mut Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("PRODUCTS", "DELETE")?;
    let id = parse_id(id)?;
    let tx = conn.transaction()?;
    let before = fetch(&tx, &id)?.ok_or_else(|| ApiError::not_found("Supplier not found"))?;
    let name = before["name"].as_str().unwrap_or("");
    if db::count(&tx, "SELECT count(*) FROM batches WHERE supplier = ?1 OR supplier = ?2 OR supplier_id = ?2", &[&name, &id])? > 0 {
        return Err(ApiError::bad_request("Cannot delete supplier as it is linked to inventory batches."));
    }
    tx.execute("DELETE FROM suppliers WHERE _id = ?", [&id])?;
    tx.commit()?;
    audit::log(conn, req, "SUPPLIER_DELETE", "SUPPLIERS", Some(&before), None);
    ok(json!({ "message": "Supplier deleted" }))
}

fn history(conn: &Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("PRODUCTS", "VIEW")?;
    let id = parse_id(id)?;
    let s = fetch(conn, &id)?.ok_or_else(|| ApiError::not_found("Supplier not found"))?;
    let name = s["name"].as_str().unwrap_or("");
    let mut rows = db::query_all(
        conn,
        "SELECT b.*, p._id AS p_id, p.name AS p_name, p.strength AS p_strength
         FROM (SELECT * FROM batches WHERE supplier = ?1 OR supplier = ?2 OR supplier_id = ?1 ORDER BY created_at DESC LIMIT 1000) b
         LEFT JOIN products p ON p._id = b.product_id ORDER BY b.created_at DESC",
        &[&id, &name],
    )?;
    for r in rows.iter_mut() {
        let o = r.as_object_mut().unwrap();
        let (pid, pn, ps) = (o.remove("p_id").unwrap(), o.remove("p_name").unwrap(), o.remove("p_strength").unwrap());
        o.insert("product".into(), if pid.is_null() { Value::Null } else { json!({ "_id": pid, "name": pn, "strength": ps }) });
    }
    ok(Value::Array(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;

    fn body(r: ApiResult) -> Value {
        match r.unwrap() {
            Resp::Json { body, .. } => body,
            _ => panic!(),
        }
    }

    #[test]
    fn supplier_rename_history_delete() {
        let mut conn = db::test_conn();
        let s = auth::test_session(&conn);
        let mut call = |m: &str, p: &str, b: Value| handle(&mut conn, &Req::new(m, p, b).with_session(s.clone())).unwrap();
        let id = body(call("POST", "/api/suppliers", json!({"name":" Acme Pharma ","email":""})))["_id"].as_str().unwrap().to_string();
        assert_eq!(call("POST", "/api/suppliers", json!({"name":"ACME pharma"})).unwrap_err().message, "Supplier with this name already exists");
        assert!(call("POST", "/api/suppliers", json!({"name":"A"})).unwrap_err().message.starts_with("Validation failed: name:"));
        assert_eq!(call("GET", "/api/suppliers/nothex", Value::Null).unwrap_err().message, "Invalid supplier ID");
        drop(call);
        conn.execute_batch("INSERT INTO categories (_id,name,created_at) VALUES ('c','C','t'); INSERT INTO manufacturers (_id,name,created_at) VALUES ('m','M','t');
            INSERT INTO products (_id,name,strength,unit_of_measure,category_id,manufacturer_id,created_at) VALUES ('p1','Paracetamol','500mg','Strip','c','m','t');
            INSERT INTO batches (_id,product_id,batch_number,supplier,created_at) VALUES ('b1','p1','B1','Acme Pharma','2024-01-01');
            INSERT INTO batches (_id,product_id,batch_number,supplier,created_at) VALUES ('b2','p1','B2','Other','2024-01-02');").unwrap();
        let mut call = |m: &str, p: &str, b: Value| handle(&mut conn, &Req::new(m, p, b).with_session(s.clone())).unwrap();
        assert_eq!(call("DELETE", &format!("/api/suppliers/{id}"), Value::Null).unwrap_err().status, 400);
        body(call("PUT", &format!("/api/suppliers/{id}"), json!({"name":"Acme Ltd","phone":"1"})));
        let h = body(call("GET", &format!("/api/suppliers/{id}/history"), Value::Null));
        assert_eq!(h.as_array().unwrap().len(), 1);
        assert_eq!((h[0]["supplier"].as_str(), h[0]["product"]["name"].as_str(), h[0]["product"]["strength"].as_str()), (Some("Acme Ltd"), Some("Paracetamol"), Some("500mg")));
        drop(call);
        conn.execute("DELETE FROM batches", []).unwrap();
        let mut call = |m: &str, p: &str, b: Value| handle(&mut conn, &Req::new(m, p, b).with_session(s.clone())).unwrap();
        assert_eq!(body(call("DELETE", &format!("/api/suppliers/{id}"), Value::Null))["message"], "Supplier deleted");
        assert_eq!(call("GET", "/api/suppliers", Value::Null).map(|_| ()).is_ok(), true);
        let n: i64 = conn.query_row("SELECT count(*) FROM audit_logs WHERE module='SUPPLIERS'", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 3);
    }

    #[test]
    fn supplier_permission_denied() {
        let mut conn = db::test_conn();
        let mut s = auth::test_session(&conn);
        s.role = "CUSTOM".into();
        s.permissions = vec![];
        assert_eq!(handle(&mut conn, &Req::new("GET", "/api/suppliers", Value::Null).with_session(s)).unwrap().unwrap_err().status, 403);
    }
}
