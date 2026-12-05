//! /api/products, /api/products/[id], /api/products/[id]/logs, /api/products/bulk
use super::categories::{is_id, js_type};
use crate::api::*;
use crate::{audit, db, util};
use rusqlite::types::Value as Sql;
use rusqlite::{params_from_iter, Connection};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

const MAX_PAGE_SIZE: i64 = 200;
const MAX_SEARCH_TOKENS: usize = 6;
const MAX_BULK_ROWS: usize = 1000;
const PLACEHOLDER_ID: &str = "000000000000000000000000";

const OPT_STRINGS: &[&str] = &[
    "generic_name", "brand", "sku", "schedule_class", "hsn_code", "ndc_code", "strength", "dosage_form",
    "route_of_administration", "active_ingredients", "storage_conditions", "pregnancy_category", "package_type", "rack_number",
];

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if segs.first() != Some(&"products") {
        return None;
    }
    match (req.method.as_str(), segs.as_slice()) {
        ("GET", [_]) => Some(list(conn, req)),
        ("POST", [_]) => Some(create(conn, req)),
        ("POST", [_, "bulk"]) => Some(bulk(conn, req)),
        ("GET", [_, id, "logs"]) => Some(logs(conn, req, id)),
        ("GET", [_, id]) => Some(get_one(conn, req, id)),
        ("PUT", [_, id]) => Some(update(conn, req, id)),
        _ => None,
    }
}

// ---------------------------------------------------------------- validation (port of productSchema)
type Issues = Vec<(String, String)>;
type Cols = Vec<(&'static str, Sql)>;

fn txt(s: Option<String>) -> Sql {
    s.map_or(Sql::Null, Sql::Text)
}

/// z.coerce.number(): Number(x). `None` means NaN.
fn coerce_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() { Some(0.0) } else { t.parse::<f64>().ok().filter(|f| f.is_finite()) }
        }
        Value::Bool(b) => Some(*b as u8 as f64),
        _ => None,
    }
}

/// Null is treated like "missing" everywhere (the edit form echoes back the nulls GET now returns).
fn present<'a>(b: &'a Value, k: &str) -> Option<&'a Value> {
    b.get(k).filter(|v| !v.is_null())
}

fn parse_product(b: &Value) -> Result<Cols, Issues> {
    let mut issues: Issues = Vec::new();
    let mut cols: Cols = Vec::new();
    if !b.is_object() {
        return Err(vec![(String::new(), format!("Invalid input: expected object, received {}", js_type(Some(b))))]);
    }
    let not_str = |k: &str, v: Option<&Value>| (k.to_string(), format!("Invalid input: expected string, received {}", js_type(v)));

    match present(b, "name") {
        Some(Value::String(s)) => {
            let t = s.trim();
            let n = t.chars().count();
            if n < 2 {
                issues.push(("name".into(), "Medicine Name is required".into()));
            } else if n > 200 {
                issues.push(("name".into(), "Medicine Name is too long".into()));
            }
            cols.push(("name", Sql::Text(t.to_string())));
        }
        o => issues.push(not_str("name", o)),
    }
    for (k, msg) in [("category_id", "Please select a valid Category"), ("manufacturer_id", "Please select a valid Manufacturer")] {
        match present(b, k) {
            Some(Value::String(s)) => {
                if !is_id(s) {
                    issues.push((k.into(), msg.into()));
                }
                cols.push((if k == "category_id" { "category_id" } else { "manufacturer_id" }, Sql::Text(s.clone())));
            }
            o => issues.push(not_str(k, o)),
        }
    }
    match present(b, "barcode") {
        None => cols.push(("barcode", Sql::Null)),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.chars().count() > 64 {
                issues.push(("barcode".into(), "Barcode is too long".into()));
            }
            cols.push(("barcode", txt(Some(t.to_string()).filter(|t| !t.is_empty()))));
        }
        o => issues.push(not_str("barcode", o)),
    }
    for k in OPT_STRINGS {
        match present(b, k) {
            None => cols.push((k, Sql::Null)),
            Some(Value::String(s)) if s.chars().count() > 1000 => issues.push((k.to_string(), "Too big: expected string to have <=1000 characters".into())),
            Some(Value::String(s)) => cols.push((k, txt(Some(s.clone()).filter(|s| !s.is_empty())))),
            o => issues.push(not_str(k, o)),
        }
    }
    match present(b, "requires_prescription") {
        None => cols.push(("requires_prescription", Sql::Integer(0))),
        Some(Value::Bool(v)) => cols.push(("requires_prescription", Sql::Integer(*v as i64))),
        o => issues.push(("requires_prescription".into(), format!("Invalid input: expected boolean, received {}", js_type(o)))),
    }
    match present(b, "unit_of_measure") {
        Some(Value::String(s)) => {
            if s.is_empty() {
                issues.push(("unit_of_measure".into(), "Unit of Measure is required".into()));
            } else if s.chars().count() > 100 {
                issues.push(("unit_of_measure".into(), "Too big: expected string to have <=100 characters".into()));
            }
            cols.push(("unit_of_measure", Sql::Text(s.clone())));
        }
        o => issues.push(not_str("unit_of_measure", o)),
    }
    for (k, min, default) in [("package_size", 1.0, 1.0), ("minimum_stock", 0.0, 0.0), ("tax_rate", 0.0, 0.0)] {
        match present(b, k) {
            None => cols.push((k, Sql::Real(default))),
            Some(v) => match coerce_num(v) {
                None => issues.push((k.into(), "Invalid input: expected number, received NaN".into())),
                Some(n) if n < min => issues.push((k.into(), format!("Too small: expected number to be >={min}"))),
                Some(n) => cols.push((k, Sql::Real(n))),
            },
        }
    }
    match present(b, "status") {
        None => cols.push(("status", Sql::Text("ACTIVE".into()))),
        Some(Value::String(s)) if s == "ACTIVE" || s == "INACTIVE" => cols.push(("status", Sql::Text(s.clone()))),
        _ => issues.push(("status".into(), "Invalid option: expected one of \"ACTIVE\"|\"INACTIVE\"".into())),
    }
    if issues.is_empty() { Ok(cols) } else { Err(issues) }
}

fn issues_to_err(issues: Issues) -> ApiError {
    let s: Vec<String> = issues.iter().map(|(p, m)| if p.is_empty() { m.clone() } else { format!("{p}: {m}") }).collect();
    ApiError::validation(s.join(", "))
}

fn col<'a>(cols: &'a Cols, k: &str) -> &'a Sql {
    &cols.iter().find(|(c, _)| *c == k).unwrap().1
}
fn col_str(cols: &Cols, k: &str) -> Option<String> {
    match col(cols, k) {
        Sql::Text(s) => Some(s.clone()),
        _ => None,
    }
}

// ---------------------------------------------------------------- row shaping
fn fix_product(p: &mut Value) {
    db::fix_row(p, &["requires_prescription"], &[]);
}

fn lookup_map(conn: &Connection, table: &str) -> rusqlite::Result<HashMap<String, Value>> {
    Ok(db::query_all(conn, &format!("SELECT * FROM {table}"), &[])?
        .into_iter()
        .map(|r| (r["_id"].as_str().unwrap_or("").to_string(), r))
        .collect())
}

/// Attach the joined `category` / `manufacturer` objects (null when dangling).
fn attach(conn: &Connection, rows: &mut [Value]) -> rusqlite::Result<()> {
    let cats = lookup_map(conn, "categories")?;
    let mfrs = lookup_map(conn, "manufacturers")?;
    for r in rows {
        fix_product(r);
        let c = r["category_id"].as_str().and_then(|i| cats.get(i)).cloned().unwrap_or(Value::Null);
        let m = r["manufacturer_id"].as_str().and_then(|i| mfrs.get(i)).cloned().unwrap_or(Value::Null);
        r["category"] = c;
        r["manufacturer"] = m;
    }
    Ok(())
}

fn find_product(conn: &Connection, id: &str) -> rusqlite::Result<Option<Value>> {
    let mut p = db::query_one(conn, "SELECT * FROM products WHERE _id = ?", &[&id])?;
    if let Some(p) = p.as_mut() {
        fix_product(p);
    }
    Ok(p)
}

/// parseInt(x, 10) || fallback
fn parse_int(s: Option<&str>) -> Option<i64> {
    let s = s?.trim_start();
    let end = s.char_indices().find(|(i, c)| !(c.is_ascii_digit() || (*i == 0 && (*c == '-' || *c == '+')))).map_or(s.len(), |(i, _)| i);
    s[..end].parse().ok().filter(|n| *n != 0)
}

// ---------------------------------------------------------------- handlers
fn list(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("PRODUCTS", "VIEW")?;
    let paginated = req.query.contains_key("limit");
    let limit = parse_int(req.q("limit")).unwrap_or(100).clamp(1, MAX_PAGE_SIZE);
    let offset = parse_int(req.q("offset")).unwrap_or(0).max(0);
    let query: String = req.q("q").unwrap_or("").trim().chars().take(100).collect();

    // Every word must match somewhere ("para 500" finds "Paracetamol 500mg")
    let mut where_sql = String::new();
    let mut args: Vec<Sql> = Vec::new();
    let tokens: Vec<&str> = query.split_whitespace().take(MAX_SEARCH_TOKENS).collect();
    for (i, t) in tokens.iter().enumerate() {
        where_sql.push_str(if i == 0 { " WHERE " } else { " AND " });
        let p = i + 1;
        where_sql.push_str(&format!("(name LIKE ?{p} ESCAPE '\\' OR generic_name LIKE ?{p} ESCAPE '\\' OR brand LIKE ?{p} ESCAPE '\\' OR barcode LIKE ?{p} ESCAPE '\\' OR sku LIKE ?{p} ESCAPE '\\')"));
        args.push(Sql::Text(format!("%{}%", util::escape_like(t))));
    }
    let stock = "COALESCE((SELECT SUM(qty_available) FROM batches b WHERE b.product_id = products._id), 0) AS total_stock";
    let mut sql = format!("SELECT products.*, {stock} FROM products{where_sql}");
    if paginated {
        sql.push_str(&format!(" ORDER BY name COLLATE BINARY, _id LIMIT {limit} OFFSET {offset}"));
    } else {
        sql.push_str(" ORDER BY rowid");
    }
    let refs: Vec<&dyn rusqlite::ToSql> = args.iter().map(|a| a as &dyn rusqlite::ToSql).collect();
    let mut items = db::query_all(conn, &sql, &refs)?;
    attach(conn, &mut items)?;
    if !paginated {
        return ok(Value::Array(items));
    }
    let total = db::count(conn, &format!("SELECT count(*) FROM products{where_sql}"), &refs)?;
    ok(json!({ "items": items, "total": total, "offset": offset, "limit": limit, "hasMore": offset + (items.len() as i64) < total }))
}

fn get_one(conn: &Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("PRODUCTS", "VIEW")?;
    if !is_id(id) {
        return Err(ApiError::bad_request("Invalid Product ID"));
    }
    let mut rows: Vec<Value> = find_product(conn, id)?.into_iter().collect();
    if rows.is_empty() {
        return Err(ApiError::not_found("Product not found"));
    }
    attach(conn, &mut rows)?;
    ok(rows.remove(0))
}

/// Shared by POST and PUT: category / manufacturer must exist, barcode must be unused.
fn check_refs(conn: &Connection, cols: &Cols, except: Option<&str>) -> Result<(), ApiError> {
    let cat = col_str(cols, "category_id").unwrap_or_default();
    if db::count(conn, "SELECT count(*) FROM categories WHERE _id = ?", &[&cat])? == 0 {
        return Err(ApiError::bad_request("Invalid category selected"));
    }
    let mfr = col_str(cols, "manufacturer_id").unwrap_or_default();
    if db::count(conn, "SELECT count(*) FROM manufacturers WHERE _id = ?", &[&mfr])? == 0 {
        return Err(ApiError::bad_request("Invalid manufacturer selected"));
    }
    if let Some(bc) = col_str(cols, "barcode") {
        if db::count(conn, "SELECT count(*) FROM products WHERE barcode = ?1 AND _id <> ?2", &[&bc, &except.unwrap_or("")])? > 0 {
            return Err(ApiError::bad_request("A product with this barcode already exists"));
        }
    }
    Ok(())
}

fn dup_barcode(e: rusqlite::Error) -> ApiError {
    match ApiError::from(e) {
        c if c.status == 409 => ApiError::conflict("A product with this barcode already exists"),
        o => o,
    }
}

fn insert_product(conn: &Connection, cols: &Cols, now: &str) -> rusqlite::Result<String> {
    let id = util::new_id();
    let names: Vec<&str> = cols.iter().map(|(c, _)| *c).collect();
    let marks = vec!["?"; names.len() + 2].join(",");
    let mut vals: Vec<Sql> = vec![Sql::Text(id.clone())];
    vals.extend(cols.iter().map(|(_, v)| v.clone()));
    vals.push(Sql::Text(now.to_string()));
    conn.execute(&format!("INSERT INTO products (_id, {}, created_at) VALUES ({marks})", names.join(", ")), params_from_iter(vals))?;
    Ok(id)
}

fn create(conn: &mut Connection, req: &Req) -> ApiResult {
    req.require_permission("PRODUCTS", "CREATE")?;
    let cols = parse_product(&req.body).map_err(issues_to_err)?;
    check_refs(conn, &cols, None)?;
    let id = insert_product(conn, &cols, &util::now_iso()).map_err(dup_barcode)?;
    audit::log(conn, req, "CREATE_PRODUCT", "PRODUCTS", None, find_product(conn, &id)?.as_ref());
    created(json!({ "_id": id, "message": "Product created successfully" }))
}

fn update(conn: &mut Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("PRODUCTS", "UPDATE")?;
    if !is_id(id) {
        return Err(ApiError::bad_request("Invalid Product ID"));
    }
    let cols = parse_product(&req.body).map_err(issues_to_err)?;
    check_refs(conn, &cols, Some(id))?;
    let Some(before) = find_product(conn, id)? else {
        return Err(ApiError::not_found("Product not found"));
    };
    // Full replace, like the old $set of every schema key (absent optionals become null).
    let sets: Vec<String> = cols.iter().map(|(c, _)| format!("{c} = ?")).collect();
    let mut vals: Vec<Sql> = cols.iter().map(|(_, v)| v.clone()).collect();
    vals.push(Sql::Text(util::now_iso()));
    vals.push(Sql::Text(id.to_string()));
    conn.execute(&format!("UPDATE products SET {}, updated_at = ? WHERE _id = ?", sets.join(", ")), params_from_iter(vals)).map_err(dup_barcode)?;
    audit::log(conn, req, "EDIT_PRODUCT", "PRODUCTS", Some(&before), find_product(conn, id)?.as_ref());
    ok(json!({ "message": "Product updated successfully" }))
}

fn logs(conn: &Connection, req: &Req, id: &str) -> ApiResult {
    req.require_permission("PRODUCTS", "VIEW")?;
    let mut rows = db::query_all(
        conn,
        "SELECT a.*, COALESCE(NULLIF(u.name, ''), u.email) AS user_label FROM audit_logs a LEFT JOIN users u ON u._id = a.user_id
         WHERE a.module = 'PRODUCTS' AND (json_extract(a.after, '$._id') = ?1 OR json_extract(a.before, '$._id') = ?1)
         ORDER BY a.timestamp DESC LIMIT 50",
        &[&id],
    )?;
    for r in rows.iter_mut() {
        db::fix_row(r, &[], &["before", "after"]);
        let name = match (r["user_id"].is_null(), r["user_label"].as_str()) {
            (true, _) => "System".to_string(),
            (false, Some(n)) => n.to_string(),
            (false, None) => "Staff Member".to_string(),
        };
        let o = r.as_object_mut().unwrap();
        o.remove("user_label");
        o.insert("userName".into(), Value::String(name));
    }
    ok(Value::Array(rows))
}

// ---------------------------------------------------------------- bulk upload
/// JS `value?.toString()` for CSV cells (strings) and JSON scalars.
fn js_str(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Null => None,
        Value::String(s) => Some(s.clone()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Number(n) => Some(n.to_string()),
        Value::Array(_) => Some(String::new()),
        Value::Object(_) => Some("[object Object]".into()),
    }
}
fn trimmed(v: Option<&Value>) -> Option<String> {
    js_str(v).map(|s| s.trim().to_string())
}
fn nonempty(v: Option<&Value>) -> Option<String> {
    trimmed(v).filter(|s| !s.is_empty())
}

/// Empty -> fallback; otherwise pass the raw text through so validation reports non-numeric input.
fn numeric_cell(v: Option<&Value>, fallback: Option<f64>) -> Option<Value> {
    match trimmed(v) {
        Some(s) if !s.is_empty() => Some(Value::String(s)),
        _ => fallback.map(|f| json!(f)),
    }
}

fn looks_scientific(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    let Some((mant, exp)) = l.split_once('e') else { return false };
    let (int, frac) = mant.split_once('.').map_or((mant, None), |(a, b)| (a, Some(b)));
    let digits = |x: &str| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit());
    digits(int) && frac.map_or(true, digits) && digits(exp.strip_prefix(['+', '-']).unwrap_or(exp))
}

fn bad_name(n: &str, max: usize) -> bool {
    let c = n.chars().count();
    c < 2 || c > max
}

fn resolve_name(conn: &Connection, table: &str, name: &str) -> rusqlite::Result<String> {
    if let Some(r) = db::query_one(conn, &format!("SELECT _id FROM {table} WHERE name = ? COLLATE NOCASE"), &[&name])? {
        return Ok(r["_id"].as_str().unwrap_or("").to_string());
    }
    let id = util::new_id();
    conn.execute(&format!("INSERT INTO {table} (_id, name, created_at) VALUES (?,?,?)"), rusqlite::params![id, name, util::now_iso()])?;
    Ok(id)
}

fn bulk(conn: &mut Connection, req: &Req) -> ApiResult {
    req.require_permission("PRODUCTS", "CREATE")?;
    let rows = match req.body.as_array() {
        Some(a) if !a.is_empty() => a,
        _ => return Err(ApiError::bad_request("Invalid payload. Expected a non-empty array of products.")),
    };
    if rows.len() > MAX_BULK_ROWS {
        return Err(ApiError::bad_request(format!("Too many rows ({}). Upload at most {MAX_BULK_ROWS} products per file.", rows.len())));
    }
    if rows.iter().any(|r| !r.is_object()) {
        return Err(ApiError::bad_request("Invalid payload. Each row must be an object."));
    }

    // Unique names, case-insensitive, first spelling wins
    let unique = |key: &str| -> Vec<String> {
        let mut seen: HashMap<String, ()> = HashMap::new();
        let mut out = Vec::new();
        for r in rows {
            if let Some(v) = nonempty(r.get(key)) {
                if seen.insert(v.to_lowercase(), ()).is_none() {
                    out.push(v);
                }
            }
        }
        out
    };
    let cat_names = unique("category_name");
    let mfr_names = unique("manufacturer_name");
    if cat_names.is_empty() || mfr_names.is_empty() {
        return Err(ApiError::bad_request("Each product must have a category_name and manufacturer_name."));
    }

    let mut bc_counts: HashMap<String, usize> = HashMap::new();
    for r in rows {
        if let Some(bc) = nonempty(r.get("barcode")) {
            *bc_counts.entry(bc).or_default() += 1;
        }
    }

    // Validate every row before touching the database
    let mut valid: Vec<(usize, String, String, Cols)> = Vec::new();
    let mut errors: Vec<String> = Vec::new();
    for (i, raw) in rows.iter().enumerate() {
        let n = i + 2; // row 1 is the header
        let (Some(cat), Some(mfr)) = (nonempty(raw.get("category_name")), nonempty(raw.get("manufacturer_name"))) else {
            errors.push(format!("Row {n}: category_name and manufacturer_name are required."));
            continue;
        };
        if bad_name(&cat, 100) {
            errors.push(format!("Row {n} [category_name]: must be 2-100 characters."));
            continue;
        }
        if bad_name(&mfr, 120) {
            errors.push(format!("Row {n} [manufacturer_name]: must be 2-120 characters."));
            continue;
        }
        let status = nonempty(raw.get("status")).map(|s| s.to_uppercase());
        if matches!(&status, Some(s) if s != "ACTIVE" && s != "INACTIVE") {
            errors.push(format!("Row {n} [status]: must be ACTIVE or INACTIVE."));
            continue;
        }
        let barcode = nonempty(raw.get("barcode"));
        if let Some(bc) = &barcode {
            if looks_scientific(bc) {
                errors.push(format!("Row {n}: Barcode '{bc}' looks like Excel scientific notation. Format the barcode column as Text and re-export the CSV."));
                continue;
            }
            if db::count(conn, "SELECT count(*) FROM products WHERE barcode = ?", &[bc])? > 0 {
                errors.push(format!("Row {n}: Barcode '{bc}' already exists in database."));
                continue;
            }
            if bc_counts.get(bc).copied().unwrap_or(0) > 1 {
                errors.push(format!("Row {n}: Barcode '{bc}' is duplicated multiple times in the uploaded file."));
                continue;
            }
        }
        let rx = match raw.get("requires_prescription") {
            Some(Value::Bool(b)) => *b,
            Some(v @ (Value::String(_) | Value::Number(_))) => {
                ["true", "1", "yes", "y"].contains(&js_str(Some(v)).unwrap_or_default().trim().to_lowercase().as_str())
            }
            _ => false,
        };
        let mut item = Map::new();
        item.insert("name".into(), json!(trimmed(raw.get("name")).unwrap_or_default()));
        item.insert("category_id".into(), json!(PLACEHOLDER_ID));
        item.insert("manufacturer_id".into(), json!(PLACEHOLDER_ID));
        if let Some(bc) = barcode {
            item.insert("barcode".into(), json!(bc));
        }
        for k in OPT_STRINGS.iter() {
            if let Some(v) = nonempty(raw.get(k)) {
                item.insert((*k).into(), json!(v));
            }
        }
        item.insert("requires_prescription".into(), json!(rx));
        item.insert("unit_of_measure".into(), json!(trimmed(raw.get("unit_of_measure")).unwrap_or_default()));
        for (k, fb) in [("package_size", None), ("minimum_stock", Some(0.0)), ("tax_rate", Some(0.0))] {
            if let Some(v) = numeric_cell(raw.get(k), fb) {
                item.insert(k.into(), v);
            }
        }
        item.insert("status".into(), json!(if status.as_deref() == Some("INACTIVE") { "INACTIVE" } else { "ACTIVE" }));
        match parse_product(&Value::Object(item)) {
            Ok(cols) => valid.push((n, cat, mfr, cols)),
            Err(iss) => errors.extend(iss.into_iter().map(|(p, m)| format!("Row {n} [{p}]: {m}"))),
        }
    }
    if !errors.is_empty() {
        return Err(bulk_error("Validation failed for some items.", &errors, Some(errors.len())));
    }
    if valid.is_empty() {
        return Err(ApiError::bad_request("No valid products found to insert."));
    }

    // One transaction: new categories/manufacturers + products. Rows that lose a barcode race are
    // skipped and reported (unordered insert, as before); if nothing is saved everything rolls back.
    let tx = conn.transaction()?;
    let mut cat_map: HashMap<String, String> = HashMap::new();
    for n in &cat_names {
        cat_map.insert(n.to_lowercase(), resolve_name(&tx, "categories", n)?);
    }
    let mut mfr_map: HashMap<String, String> = HashMap::new();
    for n in &mfr_names {
        mfr_map.insert(n.to_lowercase(), resolve_name(&tx, "manufacturers", n)?);
    }
    let now = util::now_iso();
    let mut inserted: Vec<String> = Vec::new();
    let mut failed: Vec<String> = Vec::new();
    for (n, cat, mfr, mut cols) in valid {
        for (k, map, name) in [("category_id", &cat_map, &cat), ("manufacturer_id", &mfr_map, &mfr)] {
            let id = map.get(&name.to_lowercase()).cloned().unwrap_or_default();
            if let Some(c) = cols.iter_mut().find(|(c, _)| *c == k) {
                c.1 = Sql::Text(id);
            }
        }
        match insert_product(&tx, &cols, &now) {
            Ok(id) => inserted.push(id),
            Err(e) => {
                let dup = matches!(&e, rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::ConstraintViolation);
                failed.push(if dup { format!("Row {n}: Barcode already exists in database.") } else { format!("Row {n}: Could not be saved.") });
            }
        }
    }
    if inserted.is_empty() {
        drop(tx);
        return Err(ApiError { status: 409, message: "No products were saved.".into(), extra: Some(json!({ "details": failed.iter().take(50).collect::<Vec<_>>() })) });
    }
    tx.commit()?;
    let count = inserted.len();
    audit::log(conn, req, "BULK_CREATE_PRODUCTS", "PRODUCTS", None,
        Some(&json!({ "bulk_count": count, "failed_count": failed.len(), "inserted_sample": inserted.iter().take(5).collect::<Vec<_>>() })));
    let mut body = json!({
        "message": if failed.is_empty() { format!("Successfully uploaded {count} products.") }
                   else { format!("Uploaded {count} products. {} row(s) were skipped.", failed.len()) },
        "count": count,
    });
    if !failed.is_empty() {
        body["details"] = json!(failed.iter().take(50).collect::<Vec<_>>());
    }
    created(body)
}

/// 400 carrying the validation report (`details`, optional `total_errors`) next to `error`.
fn bulk_error(msg: &str, errors: &[String], total: Option<usize>) -> ApiError {
    let mut extra = json!({ "details": errors.iter().take(50).collect::<Vec<_>>() });
    if let Some(t) = total {
        extra["total_errors"] = json!(t);
    }
    ApiError { status: 400, message: msg.into(), extra: Some(extra) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;

    fn run(conn: &mut Connection, s: &SessionUser, m: &str, path: &str, body: Value) -> ApiResult {
        handle(conn, &Req::new(m, path, body).with_session(s.clone())).expect("route")
    }
    fn json_of(r: ApiResult) -> (u16, Value) {
        match r.unwrap() {
            Resp::Json { status, body } => (status, body),
            _ => panic!(),
        }
    }
    fn seed(conn: &Connection) -> (String, String) {
        conn.execute("INSERT INTO categories (_id,name,created_at) VALUES (?,'Tabs',?)", [&"a".repeat(24), &util::now_iso()]).unwrap();
        conn.execute("INSERT INTO manufacturers (_id,name,created_at) VALUES (?,'Cipla',?)", [&"b".repeat(24), &util::now_iso()]).unwrap();
        ("a".repeat(24), "b".repeat(24))
    }
    fn prod(c: &str, m: &str, name: &str, barcode: &str) -> Value {
        json!({ "name": name, "category_id": c, "manufacturer_id": m, "unit_of_measure": "Tablet", "barcode": barcode, "generic_name": "" })
    }

    #[test]
    fn create_get_update_validation_and_logs() {
        let mut conn = db::test_conn();
        let s = auth::test_session(&conn);
        let (c, m) = seed(&conn);

        let (st, b) = json_of(run(&mut conn, &s, "POST", "/api/products", prod(&c, &m, "Paracetamol 500", " 123 ")));
        assert_eq!(st, 201);
        let id = b["_id"].as_str().unwrap().to_string();

        let e = run(&mut conn, &s, "POST", "/api/products", prod(&c, &m, "Other", "123")).unwrap_err();
        assert_eq!(e.message, "A product with this barcode already exists");
        let e = run(&mut conn, &s, "POST", "/api/products", prod(&"0".repeat(24), &m, "Other", "")).unwrap_err();
        assert_eq!(e.message, "Invalid category selected");
        let e = run(&mut conn, &s, "POST", "/api/products", json!({"name":"x","category_id":"bad","manufacturer_id":m,"unit_of_measure":""})).unwrap_err();
        assert_eq!(e.message, "Validation failed: name: Medicine Name is required, category_id: Please select a valid Category, unit_of_measure: Unit of Measure is required");

        conn.execute("INSERT INTO batches (_id,product_id,batch_number,qty_available,created_at) VALUES ('x1',?1,'B1',7,'t'),('x2',?1,'B2',3,'t')", [&id]).unwrap();
        let (_, p) = json_of(run(&mut conn, &s, "GET", &format!("/api/products/{id}"), json!(null)));
        assert_eq!(p["category"]["name"], "Tabs");
        assert_eq!(p["manufacturer"]["name"], "Cipla");
        assert_eq!(p["barcode"], "123");
        assert_eq!(p["requires_prescription"], false);
        assert_eq!(p["package_size"], 1.0);

        let mut upd = prod(&c, &m, "Paracetamol 650", "123");
        upd["requires_prescription"] = json!(true);
        upd["minimum_stock"] = json!("5");
        let (st, _) = json_of(run(&mut conn, &s, "PUT", &format!("/api/products/{id}"), upd));
        assert_eq!(st, 200);
        let (_, list) = json_of(run(&mut conn, &s, "GET", "/api/products", json!(null)));
        assert_eq!(list[0]["name"], "Paracetamol 650");
        assert_eq!(list[0]["total_stock"], 10.0);
        assert_eq!(list[0]["requires_prescription"], true);
        assert_eq!(list[0]["minimum_stock"], 5.0);

        let (_, logs) = json_of(run(&mut conn, &s, "GET", &format!("/api/products/{id}/logs"), json!(null)));
        let actions: Vec<_> = logs.as_array().unwrap().iter().map(|l| l["action"].as_str().unwrap()).collect();
        assert_eq!(actions.len(), 2);
        assert!(actions.contains(&"EDIT_PRODUCT") && actions.contains(&"CREATE_PRODUCT"));
        assert_eq!(logs[0]["userName"], "Test Owner");
    }

    #[test]
    fn pagination_and_search() {
        let mut conn = db::test_conn();
        let s = auth::test_session(&conn);
        let (c, m) = seed(&conn);
        for n in ["Paracetamol 500mg", "Amoxicillin", "Ibuprofen 400", "Para Cough 500"] {
            run(&mut conn, &s, "POST", "/api/products", prod(&c, &m, n, "")).unwrap();
        }
        let get = |conn: &mut Connection, q: &[(&str, &str)]| {
            let mut r = Req::new("GET", "/api/products", json!(null)).with_session(s.clone());
            for (k, v) in q {
                r = r.with_query(k, v);
            }
            json_of(handle(conn, &r).unwrap()).1
        };
        let p = get(&mut conn, &[("limit", "2")]);
        assert_eq!((p["total"].as_i64(), p["hasMore"].as_bool()), (Some(4), Some(true)));
        assert_eq!(p["items"][0]["name"], "Amoxicillin");
        let p = get(&mut conn, &[("limit", "2"), ("offset", "2")]);
        assert_eq!(p["hasMore"], false);
        let p = get(&mut conn, &[("limit", "10"), ("q", "para 500")]);
        assert_eq!(p["total"], 2);
        let p = get(&mut conn, &[("limit", "10"), ("q", "100%")]);
        assert_eq!(p["total"], 0);
    }

    #[test]
    fn permission_denied() {
        let mut conn = db::test_conn();
        let mut s = auth::test_session(&conn);
        s.role = "CUSTOM".into();
        s.permissions = vec![Permission { module: "PRODUCTS".into(), action: "VIEW".into() }];
        assert!(run(&mut conn, &s, "GET", "/api/products", json!(null)).is_ok());
        assert_eq!(run(&mut conn, &s, "POST", "/api/products/bulk", json!([{}])).unwrap_err().status, 403);
    }

    #[test]
    fn bulk_upload_report_and_commit() {
        let mut conn = db::test_conn();
        let s = auth::test_session(&conn);
        let (c, m) = seed(&conn);
        run(&mut conn, &s, "POST", "/api/products", prod(&c, &m, "Existing", "999")).unwrap();

        // validation failure writes nothing, reports every bad row
        let bad = json!([
            {"name":"A1","category_name":"New Cat","manufacturer_name":"Mfg","unit_of_measure":"Tablet","barcode":"999"},
            {"name":"B1","category_name":"New Cat","manufacturer_name":"Mfg","unit_of_measure":"Tablet","barcode":"1.2E+11"},
            {"name":"C1","category_name":"New Cat","manufacturer_name":"Mfg","unit_of_measure":"Tablet","tax_rate":"abc"},
            {"name":"D1","category_name":"","manufacturer_name":"Mfg","unit_of_measure":"Tablet"},
        ]);
        let e = run(&mut conn, &s, "POST", "/api/products/bulk", bad).unwrap_err();
        assert_eq!(e.status, 400);
        assert_eq!(e.message, "Validation failed for some items.");
        let x = e.extra.unwrap();
        assert_eq!(x["total_errors"], 4);
        assert_eq!(x["details"][0], "Row 2: Barcode '999' already exists in database.");
        assert_eq!(x["details"][2], "Row 4 [tax_rate]: Invalid input: expected number, received NaN");
        assert_eq!(db::count(&conn, "SELECT count(*) FROM categories", &[]).unwrap(), 1);

        let good = json!([
            {"name":"Aspirin","category_name":"tabs","manufacturer_name":"Cipla","unit_of_measure":"Tablet","barcode":"1","requires_prescription":"Yes","package_size":"10"},
            {"name":"Syrup X","category_name":"Syrups","manufacturer_name":"NewCo","unit_of_measure":"Bottle","status":"inactive"},
        ]);
        let (st, b) = json_of(run(&mut conn, &s, "POST", "/api/products/bulk", good));
        assert_eq!(st, 201);
        assert_eq!(b["count"], 2);
        assert_eq!(b["message"], "Successfully uploaded 2 products.");
        assert_eq!(db::count(&conn, "SELECT count(*) FROM categories", &[]).unwrap(), 2); // "tabs" reused
        let (_, p) = json_of(run(&mut conn, &s, "GET", "/api/products", json!(null)));
        let aspirin = p.as_array().unwrap().iter().find(|x| x["name"] == "Aspirin").unwrap();
        assert_eq!((aspirin["requires_prescription"].as_bool(), aspirin["package_size"].as_f64()), (Some(true), Some(10.0)));
        assert_eq!(aspirin["category"]["name"], "Tabs");
        let syrup = p.as_array().unwrap().iter().find(|x| x["name"] == "Syrup X").unwrap();
        assert_eq!(syrup["status"], "INACTIVE");

        assert_eq!(run(&mut conn, &s, "POST", "/api/products/bulk", json!([])).unwrap_err().message, "Invalid payload. Expected a non-empty array of products.");
    }
}
