//! /api/inventory/{adjust,batches,low-stock,movements}
use crate::api::*;
use crate::{audit, db, util};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};

fn is_hex24(s: &str) -> bool {
    s.len() == 24 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// zod `z.coerce.number()`: numbers pass, numeric strings are parsed, anything else is NaN.
fn coerce_num(v: Option<&Value>) -> Option<f64> {
    match v {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        Some(Value::Bool(b)) => Some(*b as i64 as f64),
        _ => None,
    }
    .filter(|n| n.is_finite())
}

fn int_param(req: &Req, key: &str) -> Option<i64> {
    req.q(key).and_then(|s| s.trim().parse::<i64>().ok())
}

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if segs.len() != 2 || segs[0] != "inventory" {
        return None;
    }
    Some(match (req.method.as_str(), segs[1]) {
        ("POST", "adjust") => adjust(conn, req),
        ("GET", "batches") => list_batches(conn, req),
        ("POST", "batches") => receive_batch(conn, req),
        ("GET", "low-stock") => low_stock(conn, req),
        ("GET", "movements") => movements(conn, req),
        _ => return None,
    })
}

// ---------------------------------------------------------------- adjust
fn adjust(conn: &mut Connection, req: &Req) -> ApiResult {
    let user = req.require_permission("INVENTORY", "UPDATE")?;
    let b = &req.body;
    let mut issues: Vec<String> = Vec::new();
    let batch_id = b.get("batch_id").and_then(|v| v.as_str()).unwrap_or("");
    if !is_hex24(batch_id) {
        issues.push("batch_id: Invalid Batch ID".into());
    }
    let mtype = b.get("movement_type").and_then(|v| v.as_str()).unwrap_or("");
    if !["DAMAGE", "RETURN", "ADJUSTMENT"].contains(&mtype) {
        issues.push("movement_type: Invalid option: expected one of \"DAMAGE\"|\"RETURN\"|\"ADJUSTMENT\"".into());
    }
    let qty = coerce_num(b.get("quantity"));
    match qty {
        None => issues.push("quantity: Quantity must be a number".into()),
        Some(q) if q == 0.0 => issues.push("quantity: Quantity cannot be zero".into()),
        Some(q) if q.abs() > 1_000_000.0 => issues.push("quantity: Quantity is too large".into()),
        Some(q) => {
            if mtype == "DAMAGE" && q > 0.0 {
                issues.push("quantity: Damage must reduce stock (use a negative quantity)".into());
            }
            if mtype == "RETURN" && q < 0.0 {
                issues.push("quantity: Return must add stock (use a positive quantity)".into());
            }
        }
    }
    let notes = match b.get("notes") {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => {
            if s.chars().count() > 500 {
                issues.push("notes: Notes must be 500 characters or fewer".into());
            }
            s.as_str()
        }
        _ => {
            issues.push("notes: Invalid input: expected string".into());
            ""
        }
    };
    if !issues.is_empty() {
        return Err(ApiError::validation(issues.join(", ")));
    }
    let qty = qty.unwrap();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = db::query_one(&tx, "SELECT * FROM batches WHERE _id=?", &[&batch_id])?;
    let guard = if qty < 0.0 { "AND qty_available >= ?3" } else { "AND ?3 = ?3" };
    let now = util::now_iso();
    let changed = tx.execute(
        &format!("UPDATE batches SET qty_available = qty_available + ?1, updated_at = ?2 WHERE _id = ?4 {guard}"),
        params![qty, now, -qty, batch_id],
    )?;
    let Some(before) = before.filter(|_| changed == 1) else {
        return Err(ApiError::bad_request("Batch not found, does not belong to tenant, or insufficient stock"));
    };
    let before_qty = before["qty_available"].as_f64().unwrap_or(0.0);
    tx.execute(
        "INSERT INTO stock_movements (_id, product_id, batch_id, movement_type, quantity, before_qty, after_qty, notes, created_by, created_at) VALUES (?,?,?,?,?,?,?,?,?,?)",
        params![util::new_id(), before["product_id"].as_str().unwrap_or(""), batch_id, mtype, qty, before_qty, before_qty + qty, notes, user.id, now],
    )?;
    tx.commit()?;

    let mut after = before.clone();
    after["qty_available"] = json!(before_qty + qty);
    audit::log(conn, req, "INVENTORY_ADJUSTMENT", "INVENTORY", Some(&before), Some(&after));
    ok(json!({ "message": "Stock adjusted successfully", "after_qty": before_qty + qty }))
}

// ---------------------------------------------------------------- batches
const MAX_BATCHES_LIMIT: i64 = 10_000;
/// Keeps price x qty x 100 far from f64 overflow in the POS maths.
const MAX_PRICE: f64 = 1_000_000_000.0;

fn list_batches(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("INVENTORY", "VIEW")?;
    let mut wh = String::from("1=1");
    let mut args: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(pid) = req.q("product_id").filter(|s| !s.is_empty()) {
        if !is_hex24(pid) {
            return Err(ApiError::bad_request("Invalid product ID"));
        }
        wh.push_str(" AND b.product_id = ?");
        args.push(Box::new(pid.to_string()));
    }
    if req.q("in_stock") == Some("true") {
        wh.push_str(" AND b.qty_available > 0");
    }
    let limit = int_param(req, "limit").filter(|l| *l > 0).map_or(MAX_BATCHES_LIMIT, |l| l.min(MAX_BATCHES_LIMIT));
    args.push(Box::new(limit));
    let refs: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|a| a.as_ref()).collect();
    let rows = db::query_all(
        conn,
        &format!(
            "SELECT b._id, b.product_id, b.batch_number, b.supplier, b.supplier_id, b.qty_available, b.qty_received, b.cost_price, b.selling_price,
                    b.expiry_date, b.created_at, b.updated_at,
                    p._id AS p_id, p.name AS p_name, p.strength AS p_strength, p.minimum_stock AS p_min, p.rack_number AS p_rack,
                    p.category_id AS p_cat_id, p.status AS p_status, c._id AS c_id, c.name AS c_name
             FROM batches b LEFT JOIN products p ON p._id = b.product_id LEFT JOIN categories c ON c._id = p.category_id
             WHERE {wh} ORDER BY b.created_at DESC, b._id DESC LIMIT ?"
        ),
        &refs,
    )?;
    let out: Vec<Value> = rows
        .into_iter()
        .map(|mut r| {
            let o = r.as_object_mut().unwrap();
            let mut g = |k: &str| o.remove(k).unwrap_or(Value::Null);
            let (p_id, name, strength, min, rack, cat_id, status, c_id, c_name) =
                (g("p_id"), g("p_name"), g("p_strength"), g("p_min"), g("p_rack"), g("p_cat_id"), g("p_status"), g("c_id"), g("c_name"));
            let product = if p_id.is_null() {
                Value::Null
            } else {
                let cat = if c_id.is_null() { Value::Null } else { json!({ "_id": c_id, "name": c_name }) };
                json!({ "_id": p_id, "name": name, "strength": strength, "minimum_stock": min, "rack_number": rack,
                        "category_id": cat_id, "status": status, "category": cat })
            };
            o.insert("product".into(), product);
            r
        })
        .collect();
    ok(Value::Array(out))
}

fn receive_batch(conn: &mut Connection, req: &Req) -> ApiResult {
    let user = req.require_permission("INVENTORY", "CREATE")?;
    let b = &req.body;
    let mut issues: Vec<String> = Vec::new();
    let product_id = b.get("product_id").and_then(|v| v.as_str()).unwrap_or("");
    if !is_hex24(product_id) {
        issues.push("product_id: Please select a valid Product".into());
    }
    let batch_number = b.get("batch_number").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if batch_number.is_empty() {
        issues.push("batch_number: Batch number is required".into());
    } else if batch_number.chars().count() > 64 {
        issues.push("batch_number: Batch number is too long".into());
    }
    let qty = coerce_num(b.get("qty_available"));
    match qty {
        Some(q) if q > 1_000_000.0 => issues.push("qty_available: Quantity is too large".into()),
        Some(q) if q > 0.0 => {}
        _ => issues.push("qty_available: Quantity received must be greater than zero".into()),
    }
    let cost = match b.get("cost_price") {
        None | Some(Value::Null) => Some(0.0),
        v => coerce_num(v),
    };
    if !matches!(cost, Some(c) if (0.0..=MAX_PRICE).contains(&c)) {
        issues.push("cost_price: Cost price must be between 0 and 1,000,000,000".into());
    }
    let sell = coerce_num(b.get("selling_price"));
    if !matches!(sell, Some(s) if s > 0.0 && s <= MAX_PRICE) {
        issues.push("selling_price: Selling price must be greater than zero and at most 1,000,000,000".into());
    }
    let expiry = b.get("expiry_date").and_then(|v| v.as_str()).map(|s| s.trim()).unwrap_or("");
    let expiry_ok = is_date(expiry) && chrono::NaiveDate::parse_from_str(expiry, "%Y-%m-%d").is_ok();
    if !expiry.is_empty() && !expiry_ok {
        issues.push("expiry_date: Expiry date must be in YYYY-MM-DD format".into());
    }
    if !issues.is_empty() {
        return Err(ApiError::validation(issues.join(", ")));
    }
    let (qty, cost, sell) = (qty.unwrap(), cost.unwrap(), sell.unwrap());

    if db::count(conn, "SELECT count(*) FROM products WHERE _id=?", &[&product_id])? == 0 {
        return Err(ApiError::bad_request("Invalid product selected"));
    }
    if !expiry.is_empty() && expiry < util::store_today(conn).as_str() {
        return Err(ApiError::bad_request("Expiry date is in the past. Expired stock cannot be received."));
    }

    let supplier_input = b.get("supplier").and_then(|v| v.as_str()).map(|s| s.trim()).unwrap_or("");
    let mut supplier_name = String::new();
    let mut supplier_id: Option<String> = None;
    if !supplier_input.is_empty() {
        let found = if is_hex24(supplier_input) {
            db::query_one(conn, "SELECT _id, name FROM suppliers WHERE _id=?", &[&supplier_input])?
        } else {
            db::query_one(conn, "SELECT _id, name FROM suppliers WHERE name = ? COLLATE NOCASE", &[&supplier_input])?
        };
        match found {
            None if is_hex24(supplier_input) => return Err(ApiError::bad_request("Invalid supplier selected")),
            None => supplier_name = supplier_input.to_string(),
            Some(s) => {
                supplier_name = s["name"].as_str().unwrap_or("").to_string();
                supplier_id = s["_id"].as_str().map(String::from);
            }
        }
    }

    let dup_msg = "This batch number already exists for this product";
    if db::count(conn, "SELECT count(*) FROM batches WHERE product_id=? AND batch_number = ? COLLATE NOCASE", &[&product_id, &batch_number])? > 0 {
        return Err(ApiError::conflict(dup_msg));
    }

    let id = util::new_id();
    let now = util::now_iso();
    let expiry_val: Option<&str> = if expiry.is_empty() { None } else { Some(expiry) };
    let tx = conn.transaction()?;
    tx.execute(
        "INSERT INTO batches (_id, product_id, batch_number, supplier, supplier_id, qty_available, qty_received, cost_price, selling_price, expiry_date, created_at)
         VALUES (?,?,?,?,?,?,?,?,?,?,?)",
        params![id, product_id, batch_number, supplier_name, supplier_id, qty, qty, cost, sell, expiry_val, now],
    )
    .map_err(|e| match ApiError::from(e) {
        ApiError { status: 409, .. } => ApiError::conflict(dup_msg),
        other => other,
    })?;
    let notes = if supplier_name.is_empty() { "Initial batch receiving".to_string() } else { format!("Initial batch receiving from {supplier_name}") };
    tx.execute(
        "INSERT INTO stock_movements (_id, product_id, batch_id, movement_type, quantity, before_qty, after_qty, notes, created_by, created_at)
         VALUES (?,?,?,'PURCHASE',?,0,?,?,?,?)",
        params![util::new_id(), product_id, id, qty, qty, notes, user.id, now],
    )?;
    tx.commit()?;

    let after = json!({ "_id": id, "product_id": product_id, "batch_number": batch_number, "supplier": supplier_name, "supplier_id": supplier_id,
        "qty_available": qty, "qty_received": qty, "cost_price": cost, "selling_price": sell, "expiry_date": expiry_val, "created_at": now });
    audit::log(conn, req, "ADD_STOCK_BATCH", "INVENTORY", None, Some(&after));
    created(json!({ "_id": id, "message": "Batch added and stock recorded" }))
}

// ---------------------------------------------------------------- low stock
fn low_stock(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("INVENTORY", "VIEW")?;
    let paginated = req.q("limit").is_some();
    let limit = int_param(req, "limit").filter(|l| *l != 0).unwrap_or(100).clamp(1, 200);
    let offset = int_param(req, "offset").unwrap_or(0).max(0);
    let query: String = req.q("q").unwrap_or("").trim().chars().take(100).collect();
    let today = util::store_today(conn);

    // Expired batches can't be sold, so they don't count towards available stock.
    let rows = db::query_all(
        conn,
        "SELECT * FROM (
           SELECT p._id, p.name, p.strength, p.sku, p.minimum_stock, p.rack_number, p.category_id, p.generic_name,
                  COALESCE((SELECT SUM(b.qty_available) FROM batches b
                            WHERE b.product_id = p._id AND b.qty_available > 0
                              AND (b.expiry_date IS NULL OR b.expiry_date = '' OR b.expiry_date >= ?)), 0) AS total_stock
           FROM products p WHERE p.status = 'ACTIVE')
         WHERE total_stock <= COALESCE(minimum_stock, 0)
         ORDER BY total_stock ASC, name ASC, _id ASC",
        &[&today],
    )?;
    if !paginated {
        return ok(Value::Array(rows));
    }

    let num = |r: &Value, k: &str| r[k].as_f64().unwrap_or(0.0);
    let summary = json!({
        "low_stock": rows.len(),
        "out_of_stock": rows.iter().filter(|r| num(r, "total_stock") <= 0.0).count(),
        "units_short": rows.iter().map(|r| (num(r, "minimum_stock") - num(r, "total_stock")).max(0.0)).sum::<f64>(),
    });
    let tokens: Vec<String> = query.split_whitespace().take(6).map(|t| t.to_lowercase()).collect();
    let matched: Vec<&Value> = rows
        .iter()
        .filter(|r| {
            tokens.iter().all(|t| {
                ["name", "generic_name", "sku", "strength"]
                    .iter()
                    .any(|f| r[*f].as_str().map_or(false, |s| s.to_lowercase().contains(t.as_str())))
            })
        })
        .collect();
    let total = matched.len() as i64;
    let items: Vec<Value> = matched.into_iter().skip(offset as usize).take(limit as usize).cloned().collect();
    let has_more = offset + (items.len() as i64) < total;
    ok(json!({ "items": items, "total": total, "offset": offset, "limit": limit, "hasMore": has_more, "summary": summary }))
}

// ---------------------------------------------------------------- movements
const MOVEMENT_TYPES: [&str; 5] = ["PURCHASE", "SALE", "DAMAGE", "RETURN", "ADJUSTMENT"];
const MAX_EXPORT_ROWS: i64 = 10_000;

fn is_date(s: &str) -> bool {
    s.len() == 10 && s.char_indices().all(|(i, c)| if i == 4 || i == 7 { c == '-' } else { c.is_ascii_digit() })
}

/// Start/end of a calendar day in the store's timezone, as the ISO text stored in created_at.
pub(crate) fn day_bound(conn: &Connection, day: &str, end: bool) -> Option<String> {
    use chrono::TimeZone;
    let tz: Option<String> = conn.query_row("SELECT timezone FROM store WHERE id='local'", [], |r| r.get(0)).ok().flatten();
    let tz: chrono_tz::Tz = tz.and_then(|t| t.parse().ok()).unwrap_or(chrono_tz::UTC);
    let d = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()?;
    let ndt = if end { d.and_hms_milli_opt(23, 59, 59, 999)? } else { d.and_hms_milli_opt(0, 0, 0, 0)? };
    let local = if end { tz.from_local_datetime(&ndt).latest() } else { tz.from_local_datetime(&ndt).earliest() };
    let utc = local.map(|l| l.with_timezone(&chrono::Utc)).unwrap_or_else(|| ndt.and_utc());
    Some(utc.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
}

fn movements(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("INVENTORY", "VIEW")?;
    let search = req.q("search").unwrap_or("").trim().to_string();
    let mtype = req.q("type").unwrap_or("All");
    let page = int_param(req, "page").map_or(1, |p| p.max(1));
    let limit = int_param(req, "limit").map_or(20, |l| l.clamp(1, 100));
    let is_export = req.q("export") == Some("true");

    let mut wh = String::from("1=1");
    let mut args: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if !mtype.is_empty() && mtype != "All" {
        let up = mtype.to_uppercase();
        if !MOVEMENT_TYPES.contains(&up.as_str()) {
            return Err(ApiError::bad_request("Invalid movement type"));
        }
        wh.push_str(" AND m.movement_type = ?");
        args.push(Box::new(up));
    }
    if let Some(s) = req.q("startDate").filter(|s| is_date(s)).and_then(|s| day_bound(conn, s, false)) {
        wh.push_str(" AND m.created_at >= ?");
        args.push(Box::new(s));
    }
    if let Some(e) = req.q("endDate").filter(|s| is_date(s)).and_then(|s| day_bound(conn, s, true)) {
        wh.push_str(" AND m.created_at <= ?");
        args.push(Box::new(e));
    }
    if !search.is_empty() {
        let pat = format!("%{}%", util::escape_like(&search));
        wh.push_str(
            " AND (m.batch_id LIKE ? ESCAPE '\\' OR m.notes LIKE ? ESCAPE '\\'
                   OR m.product_id IN (SELECT _id FROM products WHERE name LIKE ? ESCAPE '\\')
                   OR m.batch_id IN (SELECT _id FROM batches WHERE batch_number LIKE ? ESCAPE '\\'))",
        );
        for _ in 0..4 {
            args.push(Box::new(pat.clone()));
        }
    }
    let total = {
        let refs: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|a| a.as_ref()).collect();
        db::count(conn, &format!("SELECT count(*) FROM stock_movements m WHERE {wh}"), &refs)?
    };
    let (take, skip) = if is_export { (MAX_EXPORT_ROWS, 0) } else { (limit, (page - 1).saturating_mul(limit)) };
    args.push(Box::new(take));
    args.push(Box::new(skip));
    let refs: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|a| a.as_ref()).collect();
    let rows = db::query_all(
        conn,
        &format!(
            "SELECT m._id, m.product_id, m.batch_id, m.movement_type, m.quantity, m.before_qty, m.after_qty, m.notes, m.created_by, m.created_at,
                    p._id AS p_id, p.name AS p_name, p.strength AS p_strength,
                    b._id AS b_id, b.batch_number AS b_number, b.expiry_date AS b_expiry,
                    u._id AS u_id, u.name AS u_name, u.email AS u_email
             FROM stock_movements m
             LEFT JOIN products p ON p._id = m.product_id
             LEFT JOIN batches b ON b._id = m.batch_id
             LEFT JOIN users u ON u._id = m.created_by
             WHERE {wh} ORDER BY m.created_at DESC, m._id DESC LIMIT ? OFFSET ?"
        ),
        &refs,
    )?;
    let items: Vec<Value> = rows
        .into_iter()
        .map(|mut r| {
            let o = r.as_object_mut().unwrap();
            let mut g = |k: &str| o.remove(k).unwrap_or(Value::Null);
            let (p_id, p_name, p_str, b_id, b_num, b_exp, u_id, u_name, u_email) =
                (g("p_id"), g("p_name"), g("p_strength"), g("b_id"), g("b_number"), g("b_expiry"), g("u_id"), g("u_name"), g("u_email"));
            let nest = |id: Value, fields: Value| if id.is_null() { Value::Null } else { fields };
            o.insert("product".into(), nest(p_id.clone(), json!({ "_id": p_id, "name": p_name, "strength": p_str })));
            o.insert("batch".into(), nest(b_id.clone(), json!({ "_id": b_id, "batch_number": b_num, "expiry_date": b_exp })));
            o.insert("user".into(), nest(u_id.clone(), json!({ "_id": u_id, "name": u_name, "email": u_email })));
            r
        })
        .collect();
    let count = if is_export { items.len() as i64 } else { total };
    let mut body = json!({
        "data": items,
        "pagination": { "total": count, "page": page, "limit": limit, "totalPages": (count + limit - 1) / limit },
    });
    if is_export {
        body["truncated"] = json!(count >= MAX_EXPORT_ROWS);
        body["maxExportRows"] = json!(MAX_EXPORT_ROWS);
    }
    ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;

    struct Fx {
        conn: Connection,
        owner: SessionUser,
        product: String,
    }

    fn fx() -> Fx {
        let conn = db::test_conn();
        let owner = auth::test_session(&conn);
        let now = util::now_iso();
        conn.execute("INSERT INTO categories (_id,name,created_at) VALUES ('c1','Tabs',?)", [&now]).unwrap();
        conn.execute("INSERT INTO manufacturers (_id,name,created_at) VALUES ('m1','Acme',?)", [&now]).unwrap();
        let product = util::new_id();
        conn.execute(
            "INSERT INTO products (_id,name,category_id,manufacturer_id,unit_of_measure,minimum_stock,created_at) VALUES (?, 'Paracetamol', 'c1','m1','strip',10,?)",
            params![product, now],
        )
        .unwrap();
        Fx { conn, owner, product }
    }

    fn call(f: &mut Fx, method: &str, path: &str, body: Value, q: &[(&str, &str)]) -> Result<Value, ApiError> {
        let mut r = Req::new(method, path, body).with_session(f.owner.clone());
        for (k, v) in q {
            r = r.with_query(k, v);
        }
        match handle(&mut f.conn, &r).unwrap()? {
            Resp::Json { body, .. } => Ok(body),
            _ => panic!("binary"),
        }
    }

    fn receive(f: &mut Fx, number: &str, qty: f64, expiry: &str) -> Value {
        call(f, "POST", "/api/inventory/batches", json!({"product_id": f.product, "batch_number": number, "qty_available": qty, "selling_price": 5, "cost_price": 2, "expiry_date": expiry}), &[]).unwrap()
    }

    #[test]
    fn receive_adjust_and_ledger() {
        let mut f = fx();
        let b = receive(&mut f, "B1", 20.0, "2999-01-01");
        let id = b["_id"].as_str().unwrap().to_string();
        let pid = f.product.clone();
        let dup = call(&mut f, "POST", "/api/inventory/batches", json!({"product_id": pid, "batch_number": "b1", "qty_available": 1, "selling_price": 1}), &[]).unwrap_err();
        assert_eq!(dup.status, 409);
        let past = call(&mut f, "POST", "/api/inventory/batches", json!({"product_id": pid, "batch_number": "OLD", "qty_available": 1, "selling_price": 1, "expiry_date": "2000-01-01"}), &[]).unwrap_err();
        assert_eq!(past.status, 400);
        let bad = call(&mut f, "POST", "/api/inventory/batches", json!({"product_id": "x", "batch_number": "", "qty_available": 0, "selling_price": 0}), &[]).unwrap_err();
        assert!(bad.message.starts_with("Validation failed: product_id: Please select a valid Product, batch_number: Batch number is required"));

        let r = call(&mut f, "POST", "/api/inventory/adjust", json!({"batch_id": id, "movement_type": "DAMAGE", "quantity": -5}), &[]).unwrap();
        assert_eq!(r["after_qty"], 15.0);
        let e = call(&mut f, "POST", "/api/inventory/adjust", json!({"batch_id": id, "movement_type": "DAMAGE", "quantity": -50}), &[]).unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (400, "Batch not found, does not belong to tenant, or insufficient stock"));
        let e = call(&mut f, "POST", "/api/inventory/adjust", json!({"batch_id": id, "movement_type": "DAMAGE", "quantity": 3}), &[]).unwrap_err();
        assert!(e.message.contains("Damage must reduce stock"));
        let q: f64 = f.conn.query_row("SELECT qty_available FROM batches WHERE _id=?", [&id], |r| r.get(0)).unwrap();
        assert_eq!(q, 15.0);

        let m = call(&mut f, "GET", "/api/inventory/movements", json!(null), &[("type", "damage")]).unwrap();
        assert_eq!(m["pagination"]["total"], 1);
        assert_eq!(m["data"][0]["batch"]["batch_number"], "B1");
        assert_eq!(m["data"][0]["user"]["name"], "Test Owner");
        let m = call(&mut f, "GET", "/api/inventory/movements", json!(null), &[("search", "parac"), ("limit", "1")]).unwrap();
        assert_eq!((m["pagination"]["total"].as_i64(), m["pagination"]["totalPages"].as_i64()), (Some(2), Some(2)));
        assert_eq!(call(&mut f, "GET", "/api/inventory/movements", json!(null), &[("type", "bogus")]).unwrap_err().status, 400);

        let pid = f.product.clone();
        for (k, v) in [("expiry_date", json!("2999-13-45")), ("selling_price", json!(1e300))] {
            let mut b = json!({"product_id": pid, "batch_number": "Z", "qty_available": 1, "selling_price": 1});
            b[k] = v;
            assert_eq!(call(&mut f, "POST", "/api/inventory/batches", b, &[]).unwrap_err().status, 400);
        }
        let m = call(&mut f, "GET", "/api/inventory/movements", json!(null), &[("page", "9223372036854775807"), ("limit", "100")]).unwrap();
        assert_eq!(m["data"].as_array().unwrap().len(), 0);
        let list = call(&mut f, "GET", "/api/inventory/batches", json!(null), &[("in_stock", "true")]).unwrap();
        assert_eq!(list[0]["product"]["category"]["name"], "Tabs");
    }

    #[test]
    fn low_stock_ignores_expired_and_paginates() {
        let mut f = fx();
        receive(&mut f, "GOOD", 4.0, "2999-01-01");
        // an expired batch (inserted directly: receiving refuses expired stock) must not count
        f.conn
            .execute(
                "INSERT INTO batches (_id,product_id,batch_number,qty_available,selling_price,expiry_date,created_at) VALUES ('e1',?, 'EXP', 100, 5, '2000-01-01', ?)",
                params![f.product, util::now_iso()],
            )
            .unwrap();
        let all = call(&mut f, "GET", "/api/inventory/low-stock", json!(null), &[]).unwrap();
        assert_eq!(all[0]["total_stock"], 4.0);
        let p = call(&mut f, "GET", "/api/inventory/low-stock", json!(null), &[("limit", "10"), ("q", "para")]).unwrap();
        assert_eq!(p["total"], 1);
        assert_eq!(p["summary"]["units_short"], 6.0);
        let none = call(&mut f, "GET", "/api/inventory/low-stock", json!(null), &[("limit", "10"), ("q", "zzz")]).unwrap();
        assert_eq!(none["total"], 0);
        assert_eq!(none["summary"]["low_stock"], 1);
    }

    #[test]
    fn permission_denied() {
        let mut f = fx();
        let mut s = f.owner.clone();
        s.role = "CUSTOM".into();
        let r = Req::new("GET", "/api/inventory/batches", json!(null)).with_session(s);
        assert_eq!(handle(&mut f.conn, &r).unwrap().unwrap_err().status, 403);
    }
}
