//! /api/customers and /api/customers/[id] (port of legacy/api/customers).
use crate::api::*;
use crate::{db, util};
use chrono::Datelike;
use rusqlite::{types::ToSql, Connection};
use serde_json::{json, Value};

/// JS-style parseInt: optional sign + leading digits, else None.
pub fn parse_int(s: Option<&str>) -> Option<i64> {
    let s = s?.trim_start();
    let end = s.char_indices().take_while(|(i, c)| c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+'))).count();
    s[..end].parse().ok()
}

pub fn valid_email(e: &str) -> bool {
    let Some((l, d)) = e.split_once('@') else { return false };
    !l.is_empty() && !e.contains(char::is_whitespace) && !d.contains('@') && d.contains('.') && !d.starts_with('.') && !d.ends_with('.')
}

/// Optional string field: Ok(None) when absent/null. `trim` mirrors zod `.trim()`.
pub fn opt_str(body: &Value, key: &str, trim: bool, max: usize, too_long: &str, errs: &mut Vec<String>) -> Option<String> {
    match body.get(key) {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let s = if trim { s.trim() } else { s.as_str() };
            if s.chars().count() > max {
                errs.push(format!("{key}: {too_long}"));
                None
            } else {
                Some(s.to_string())
            }
        }
        Some(_) => {
            errs.push(format!("{key}: Invalid input: expected string, received {}", if body[key].is_number() { "number" } else { "boolean" }));
            None
        }
    }
}

pub fn opt_email(body: &Value, errs: &mut Vec<String>) -> Option<String> {
    let e = opt_str(body, "email", true, 254, "Too big: expected string to have <=254 characters", errs)?;
    if !e.is_empty() && !valid_email(&e) {
        errs.push("email: Invalid email address".into());
    }
    Some(e)
}

fn parse_id(id: &str) -> Result<String, ApiError> {
    if id.len() == 24 && id.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(id.to_ascii_lowercase())
    } else {
        Err(ApiError::bad_request("Invalid customer ID format"))
    }
}

struct Input {
    /// (column, value) for every field the body provided.
    fields: Vec<(&'static str, String)>,
    status_given: bool,
}

fn validate(body: &Value) -> Result<Input, ApiError> {
    let mut errs = vec![];
    let mut fields: Vec<(&'static str, String)> = vec![];
    let name = opt_str(body, "name", true, 120, "Name is too long", &mut errs);
    match &name {
        Some(n) if n.chars().count() >= 2 => fields.push(("name", n.clone())),
        Some(_) | None if !errs.iter().any(|e| e.starts_with("name:")) => errs.push("name: Customer name is required".into()),
        _ => {}
    }
    if let Some(v) = opt_str(body, "phone", true, 30, "Phone number is too long", &mut errs) {
        fields.push(("phone", v));
    }
    if let Some(v) = opt_email(body, &mut errs) {
        fields.push(("email", v));
    }
    if let Some(v) = opt_str(body, "address", false, 500, "Address is too long", &mut errs) {
        fields.push(("address", v));
    }
    if let Some(v) = opt_str(body, "notes", false, 2000, "Notes are too long", &mut errs) {
        fields.push(("notes", v));
    }
    if let Some(v) = opt_str(body, "date_of_birth", false, 40, "Too big: expected string to have <=40 characters", &mut errs) {
        fields.push(("date_of_birth", v));
    }
    if let Some(v) = opt_str(body, "customer_id", true, 40, "Customer ID is too long", &mut errs) {
        if !v.is_empty() {
            fields.push(("customer_id", v));
        }
    }
    let mut status_given = false;
    match body.get("status") {
        None => {}
        Some(Value::String(s)) if s == "ACTIVE" || s == "INACTIVE" => {
            status_given = true;
            fields.push(("status", s.clone()));
        }
        Some(_) => errs.push("status: Invalid option: expected one of \"ACTIVE\"|\"INACTIVE\"".into()),
    }
    if errs.is_empty() {
        Ok(Input { fields, status_given })
    } else {
        Err(ApiError::validation(errs.join(", ")))
    }
}

fn get<'a>(f: &'a [(&'static str, String)], k: &str) -> Option<&'a str> {
    f.iter().find(|(c, _)| *c == k).map(|(_, v)| v.as_str())
}

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if segs.first() != Some(&"customers") {
        return None;
    }
    match (req.method.as_str(), segs.len()) {
        ("GET", 1) => Some(list(conn, req)),
        ("POST", 1) => Some(create(conn, req)),
        ("GET", 2) => Some(detail(conn, req, segs[1])),
        ("PUT", 2) => Some(update(conn, req, segs[1])),
        ("DELETE", 2) => Some(delete(conn, req, segs[1])),
        _ => None,
    }
}

fn list(conn: &Connection, req: &Req) -> ApiResult {
    req.require_any(&[("CUSTOMERS", "VIEW"), ("POS", "VIEW"), ("SALES", "VIEW"), ("SALES", "CREATE")])?;
    let full = req.user()?.has("CUSTOMERS", "VIEW");
    let q: String = req.q("q").unwrap_or("").trim().chars().take(100).collect();
    let page = parse_int(req.q("page")).filter(|n| *n != 0).unwrap_or(1).clamp(1, 1_000_000);
    let limit = parse_int(req.q("limit")).filter(|n| *n != 0).unwrap_or(10).clamp(1, 100);
    let status = req.q("status").filter(|s| *s == "ACTIVE" || *s == "INACTIVE").map(str::to_string);
    let like = format!("%{}%", util::escape_like(&q));
    let mut conds = vec![];
    let mut params: Vec<&dyn ToSql> = vec![];
    if let Some(s) = &status {
        params.push(s);
        conds.push(format!("status = ?{}", params.len()));
    }
    if !q.is_empty() {
        params.push(&like);
        let n = params.len();
        conds.push(format!("(name LIKE ?{n} ESCAPE '\\' OR phone LIKE ?{n} ESCAPE '\\' OR email LIKE ?{n} ESCAPE '\\' OR customer_id LIKE ?{n} ESCAPE '\\')"));
    }
    let where_sql = if conds.is_empty() { String::new() } else { format!("WHERE {}", conds.join(" AND ")) };
    let total = db::count(conn, &format!("SELECT count(*) FROM customers {where_sql}"), &params)?;
    let cols = if full { "*" } else { "_id, name, phone, email, customer_id, status" };
    let (lim, off) = (limit, (page - 1) * limit);
    params.push(&lim);
    params.push(&off);
    let sql = format!(
        "SELECT {cols} FROM customers {where_sql} ORDER BY created_at DESC LIMIT ?{} OFFSET ?{}",
        params.len() - 1,
        params.len()
    );
    let customers = db::query_all(conn, &sql, &params)?;
    ok(json!({ "customers": customers, "total": total, "page": page, "totalPages": (total + limit - 1) / limit }))
}

fn next_customer_id(conn: &Connection, year: i32) -> rusqlite::Result<String> {
    let cid = format!("customer_{year}");
    // Seed once from existing ids so hand-typed or imported numbers aren't reissued.
    let max: i64 = db::query_all(conn, "SELECT customer_id FROM customers WHERE customer_id LIKE ?", &[&format!("CUST-{year}-%")])?
        .iter()
        .filter_map(|r| r["customer_id"].as_str()?.rsplit('-').next()?.parse::<i64>().ok())
        .max()
        .unwrap_or(0);
    conn.execute("INSERT OR IGNORE INTO counters (id, seq) VALUES (?, ?)", rusqlite::params![cid, max])?;
    conn.execute("UPDATE counters SET seq = seq + 1 WHERE id = ?", [&cid])?;
    let seq: i64 = conn.query_row("SELECT seq FROM counters WHERE id = ?", [&cid], |r| r.get(0))?;
    Ok(format!("CUST-{year}-{seq:04}"))
}

fn id_taken(conn: &Connection, cid: &str, except: Option<&str>) -> rusqlite::Result<bool> {
    Ok(db::count(conn, "SELECT count(*) FROM customers WHERE customer_id = ? AND _id != ?", &[&cid, &except.unwrap_or("")])? > 0)
}

fn create(conn: &mut Connection, req: &Req) -> ApiResult {
    req.require_any(&[("CUSTOMERS", "CREATE"), ("POS", "CREATE"), ("POS", "VIEW"), ("SALES", "CREATE")])?;
    if !req.body.is_object() {
        return Err(ApiError::bad_request("Invalid request body"));
    }
    let input = validate(&req.body)?;
    let tx = conn.transaction()?;
    let customer_id = match get(&input.fields, "customer_id") {
        Some(c) => {
            if id_taken(&tx, c, None)? {
                return Err(ApiError::bad_request("Customer ID already exists"));
            }
            c.to_string()
        }
        None => {
            let year = chrono::Local::now().year();
            let mut c = next_customer_id(&tx, year)?;
            for _ in 0..5 {
                if !id_taken(&tx, &c, None)? {
                    break;
                }
                c = next_customer_id(&tx, year)?;
            }
            c
        }
    };
    let id = util::new_id();
    tx.execute(
        "INSERT INTO customers (_id, customer_id, name, phone, email, address, notes, date_of_birth, status, created_at)
         VALUES (?,?,?,?,?,?,?,?,?,?)",
        rusqlite::params![
            id, customer_id, get(&input.fields, "name"), get(&input.fields, "phone"), get(&input.fields, "email"),
            get(&input.fields, "address"), get(&input.fields, "notes"), get(&input.fields, "date_of_birth"),
            get(&input.fields, "status").unwrap_or("ACTIVE"), util::now_iso()
        ],
    )?;
    tx.commit()?;
    created(json!({ "_id": id, "message": "Customer created successfully" }))
}

fn detail(conn: &Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("CUSTOMERS", "VIEW")?;
    let id = parse_id(id)?;
    let mut c = db::query_one(conn, "SELECT * FROM customers WHERE _id = ?", &[&id])?.ok_or_else(|| ApiError::not_found("Customer not found"))?;
    let sales = db::query_all(
        conn,
        "SELECT _id, invoice_no, payment_method, total, created_at FROM sales WHERE customer_id = ? ORDER BY created_at DESC LIMIT 10",
        &[&id],
    )?;
    let n = db::count(conn, "SELECT count(*) FROM sales WHERE customer_id = ?", &[&id])?;
    c["recent_sales"] = Value::Array(sales);
    c["total_sales_count"] = json!(n);
    ok(c)
}

fn update(conn: &mut Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("CUSTOMERS", "EDIT")?;
    if !req.body.is_object() {
        return Err(ApiError::bad_request("Invalid request body"));
    }
    let input = validate(&req.body)?;
    let id = parse_id(id)?;
    let _ = input.status_given; // absent status is simply not in `fields`, so it is never reset
    if let Some(c) = get(&input.fields, "customer_id") {
        if id_taken(conn, c, Some(&id))? {
            return Err(ApiError::bad_request("Customer ID already exists"));
        }
    }
    let now = util::now_iso();
    let mut sets: Vec<String> = input.fields.iter().enumerate().map(|(i, (c, _))| format!("{c} = ?{}", i + 1)).collect();
    sets.push(format!("updated_at = ?{}", input.fields.len() + 1));
    let mut params: Vec<&dyn ToSql> = input.fields.iter().map(|(_, v)| v as &dyn ToSql).collect();
    params.push(&now);
    params.push(&id);
    let sql = format!("UPDATE customers SET {} WHERE _id = ?{}", sets.join(", "), params.len());
    let n = conn.execute(&sql, params.as_slice())?;
    if n == 0 {
        return Err(ApiError::not_found("Customer not found"));
    }
    ok(json!({ "message": "Customer updated successfully" }))
}

fn delete(conn: &mut Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("CUSTOMERS", "DELETE")?;
    let id = parse_id(id)?;
    let tx = conn.transaction()?;
    if db::count(&tx, "SELECT count(*) FROM sales WHERE customer_id = ?", &[&id])? > 0 {
        let n = tx.execute("UPDATE customers SET status = 'INACTIVE', updated_at = ? WHERE _id = ?", rusqlite::params![util::now_iso(), id])?;
        if n == 0 {
            return Err(ApiError::not_found("Customer not found"));
        }
        tx.commit()?;
        return ok(json!({ "message": "Customer has associated sales. Status changed to INACTIVE." }));
    }
    if tx.execute("DELETE FROM customers WHERE _id = ?", [&id])? == 0 {
        return Err(ApiError::not_found("Customer not found"));
    }
    tx.commit()?;
    ok(json!({ "message": "Customer deleted successfully" }))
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
    fn customer_lifecycle() {
        let mut conn = db::test_conn();
        let s = auth::test_session(&conn);
        let call = |conn: &mut Connection, m: &str, p: &str, b: Value, q: &[(&str, &str)]| {
            let mut r = Req::new(m, p, b).with_session(s.clone());
            for (k, v) in q {
                r = r.with_query(k, v);
            }
            handle(conn, &r).unwrap()
        };
        let a = body(call(&mut conn, "POST", "/api/customers", json!({"name":"Asha Rao","phone":"99"}), &[]));
        let year = chrono::Local::now().year();
        let row = db::query_one(&conn, "SELECT customer_id FROM customers WHERE _id=?", &[&a["_id"].as_str().unwrap()]).unwrap().unwrap();
        assert_eq!(row["customer_id"], format!("CUST-{year}-0001"));
        // hand-typed id taking the next number is skipped; duplicate typed id rejected
        call(&mut conn, "POST", "/api/customers", json!({"name":"Bo Lee","customer_id":format!("CUST-{year}-0002")}), &[]).unwrap();
        let c = body(call(&mut conn, "POST", "/api/customers", json!({"name":"Cy Dan"}), &[]));
        let r = db::query_one(&conn, "SELECT customer_id FROM customers WHERE _id=?", &[&c["_id"].as_str().unwrap()]).unwrap().unwrap();
        assert_eq!(r["customer_id"], format!("CUST-{year}-0003"));
        let e = call(&mut conn, "POST", "/api/customers", json!({"name":"Dup","customer_id":format!("CUST-{year}-0002")}), &[]).unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (400, "Customer ID already exists"));
        assert_eq!(call(&mut conn, "POST", "/api/customers", json!({"name":"x"}), &[]).unwrap_err().message, "Validation failed: name: Customer name is required");
        // search + pagination
        let l = body(call(&mut conn, "GET", "/api/customers", Value::Null, &[("q", "asha")]));
        assert_eq!(l["total"], 1);
        let l = body(call(&mut conn, "GET", "/api/customers", Value::Null, &[("limit", "2"), ("page", "2")]));
        assert_eq!((l["customers"].as_array().unwrap().len(), l["totalPages"].clone()), (1, json!(2)));
        // update keeps status when omitted
        let id = a["_id"].as_str().unwrap().to_string();
        call(&mut conn, "PUT", &format!("/api/customers/{id}"), json!({"name":"Asha R","status":"INACTIVE"}), &[]).unwrap();
        call(&mut conn, "PUT", &format!("/api/customers/{id}"), json!({"name":"Asha Rao"}), &[]).unwrap();
        let d = body(call(&mut conn, "GET", &format!("/api/customers/{id}"), Value::Null, &[]));
        assert_eq!((d["status"].as_str(), d["name"].as_str(), d["total_sales_count"].as_i64()), (Some("INACTIVE"), Some("Asha Rao"), Some(0)));
        // delete: hard without sales, soft with sales
        conn.execute("INSERT INTO sales (_id,invoice_no,customer_id,subtotal,tax,total,payment_method,created_at) VALUES ('s1','INV-1',?,1,0,1,'CASH',?)", rusqlite::params![id, util::now_iso()]).unwrap();
        assert!(body(call(&mut conn, "DELETE", &format!("/api/customers/{id}"), Value::Null, &[]))["message"].as_str().unwrap().contains("INACTIVE"));
        let cid = c["_id"].as_str().unwrap();
        assert_eq!(body(call(&mut conn, "DELETE", &format!("/api/customers/{cid}"), Value::Null, &[]))["message"], "Customer deleted successfully");
        assert_eq!(call(&mut conn, "GET", "/api/customers/zz", Value::Null, &[]).unwrap_err().status, 400);
    }

    #[test]
    fn picker_and_permissions() {
        let mut conn = db::test_conn();
        let mut s = auth::test_session(&conn);
        conn.execute("INSERT INTO customers (_id,customer_id,name,phone,address,created_at) VALUES ('c1','C1','Zed','1','secret',?)", [util::now_iso()]).unwrap();
        s.role = "CUSTOM".into();
        s.permissions = vec![];
        assert_eq!(handle(&mut conn, &Req::new("GET", "/api/customers", Value::Null).with_session(s.clone())).unwrap().unwrap_err().status, 403);
        s.permissions = vec![Permission { module: "POS".into(), action: "VIEW".into() }];
        let l = body(handle(&mut conn, &Req::new("GET", "/api/customers", Value::Null).with_session(s)).unwrap());
        assert!(l["customers"][0].get("address").is_none() && l["customers"][0]["name"] == "Zed");
    }
}
