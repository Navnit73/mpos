//! /api/pos/{search,sell,invoices,invoices/:id,invoices/:id/pdf}
use crate::api::*;
use crate::{audit, db, util};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

mod pdf;

const POS_TAX_RATE: f64 = 0.05;
const VIEW_PERMS: [(&str, &str); 4] = [("POS", "CREATE"), ("POS", "VIEW"), ("SALES", "CREATE"), ("SALES", "VIEW")];

fn is_hex24(s: &str) -> bool {
    s.len() == 24 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// Port of posMath.lineAmount.
fn line_amount(price: f64, qty: f64, discount_pct: f64) -> f64 {
    util::round2(price * qty * (1.0 - discount_pct / 100.0))
}

/// Port of posMath.totalsFromDiscount: (subtotal, discount, tax, total).
fn totals_from_discount(lines: &[f64], discount_amount: f64) -> (f64, f64, f64, f64) {
    let subtotal = util::round2(lines.iter().sum());
    let discount = util::round2(discount_amount);
    // Round the taxable amount before applying tax so float noise can't shift the tax by a cent.
    let after = util::round2(subtotal - discount);
    let tax = util::round2(after * POS_TAX_RATE);
    (subtotal, discount, tax, util::round2(after + tax))
}

/// JS-style number text ("5", "2.5") for error messages.
fn fmt_num(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e15 {
        format!("{}", n as i64)
    } else {
        format!("{n}")
    }
}

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if segs.first() != Some(&"pos") || req.method != "GET" && req.method != "POST" {
        return None;
    }
    Some(match (req.method.as_str(), &segs[1..]) {
        ("GET", ["search"]) => search(conn, req),
        ("POST", ["sell"]) => sell(conn, req),
        ("GET", ["invoices"]) => list_invoices(conn, req),
        ("GET", ["invoices", id]) => invoice_detail(conn, req, id),
        ("GET", ["invoices", id, "pdf"]) => invoice_pdf(conn, req, id),
        _ => return None,
    })
}

// ---------------------------------------------------------------- search
fn search(conn: &Connection, req: &Req) -> ApiResult {
    req.require_any(&VIEW_PERMS)?;
    let query: String = req.q("q").unwrap_or("").trim().chars().take(100).collect();
    let today = util::store_today(conn);
    const COLS: &str = "_id, name, generic_name, brand, barcode, sku, strength, dosage_form, rack_number, active_ingredients, requires_prescription";

    let mut candidates: Vec<Value> = Vec::new();
    if !query.is_empty() && !query.contains(char::is_whitespace) {
        candidates = db::query_all(
            conn,
            &format!("SELECT {COLS} FROM products WHERE status='ACTIVE' AND (barcode = ?1 OR sku = ?1) LIMIT 5"),
            &[&query],
        )?;
    }
    if candidates.is_empty() {
        // Every word must match somewhere ("para 500" finds "Paracetamol 500mg")
        let mut wh = String::from("status='ACTIVE'");
        let mut args: Vec<String> = Vec::new();
        for t in query.split_whitespace().take(6) {
            wh.push_str(" AND (name LIKE ? ESCAPE '\\' OR generic_name LIKE ? ESCAPE '\\' OR brand LIKE ? ESCAPE '\\' OR active_ingredients LIKE ? ESCAPE '\\' OR strength LIKE ? ESCAPE '\\')");
            for _ in 0..5 {
                args.push(format!("%{}%", util::escape_like(t)));
            }
        }
        let refs: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|a| a as &dyn rusqlite::types::ToSql).collect();
        candidates = db::query_all(conn, &format!("SELECT {COLS} FROM products WHERE {wh} ORDER BY name COLLATE NOCASE, _id LIMIT 150"), &refs)?;
    }
    if candidates.is_empty() {
        return ok(json!([]));
    }

    // cost_price is deliberately NOT returned: cashiers must not see what the store paid.
    let ids: Vec<String> = candidates.iter().map(|p| p["_id"].as_str().unwrap_or("").to_string()).collect();
    let marks = vec!["?"; ids.len()].join(",");
    let refs: Vec<&dyn rusqlite::types::ToSql> = ids.iter().map(|a| a as &dyn rusqlite::types::ToSql).collect();
    let batches = db::query_all(
        conn,
        &format!("SELECT _id, product_id, batch_number, qty_available, selling_price, expiry_date FROM batches WHERE qty_available > 0 AND product_id IN ({marks})"),
        &refs,
    )?;
    let mut by_product: HashMap<String, Vec<Value>> = HashMap::new();
    for b in batches {
        by_product.entry(b["product_id"].as_str().unwrap_or("").to_string()).or_default().push(b);
    }
    let today_date = chrono::NaiveDate::parse_from_str(&today, "%Y-%m-%d").ok();

    let lower = query.to_lowercase();
    let mut ranked: Vec<(bool, i32, Value)> = candidates
        .into_iter()
        .map(|mut p| {
            let all = by_product.remove(p["_id"].as_str().unwrap_or("")).unwrap_or_default();
            let total = all.len();
            let mut sellable: Vec<Value> = all.into_iter().filter(|b| !util::is_expired(b["expiry_date"].as_str(), &today)).collect();
            // First-expiry-first-out; batches without an expiry date go last
            let key = |b: &Value| b["expiry_date"].as_str().filter(|s| !s.is_empty()).unwrap_or("9999-12-31").to_string();
            sellable.sort_by(|a, b| key(a).cmp(&key(b)));
            for b in sellable.iter_mut() {
                let days = b["expiry_date"]
                    .as_str()
                    .and_then(|e| chrono::NaiveDate::parse_from_str(e, "%Y-%m-%d").ok())
                    .zip(today_date)
                    .map(|(e, t)| (e - t).num_days());
                b["days_to_expiry"] = json!(days);
            }
            let score = if lower.is_empty() {
                0
            } else {
                let lc = |k: &str| p[k].as_str().unwrap_or("").to_lowercase();
                let name = lc("name");
                (if lc("barcode") == lower || lc("sku") == lower { 100 } else { 0 })
                    + (if name.starts_with(&lower) { 50 } else { 0 })
                    + (if name.contains(&lower) { 20 } else { 0 })
                    + (if lc("brand").contains(&lower) { 10 } else { 0 })
            };
            db::fix_row(&mut p, &["requires_prescription"], &[]);
            let in_stock = !sellable.is_empty();
            p["expired_batches"] = json!(total - sellable.len());
            p["batches"] = Value::Array(sellable);
            (in_stock, score, p)
        })
        .collect();
    // Sellable stock first, then best match, then A-Z
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0).then(b.1.cmp(&a.1)).then_with(|| {
            a.2["name"].as_str().unwrap_or("").to_lowercase().cmp(&b.2["name"].as_str().unwrap_or("").to_lowercase())
        })
    });
    ok(Value::Array(ranked.into_iter().take(20).map(|r| r.2).collect()))
}

// ---------------------------------------------------------------- sell
struct SaleItem {
    product_id: String,
    batch_id: String,
    qty: f64,
    discount: f64,
}

struct SaleInput {
    idempotency_key: Option<String>,
    customer_id: Option<String>,
    discount: f64,
    payment_method: String,
    items: Vec<SaleItem>,
}

fn strict_num(v: Option<&Value>) -> Option<f64> {
    v.and_then(|v| v.as_f64()).filter(|n| n.is_finite())
}

fn parse_sale(b: &Value) -> Result<SaleInput, ApiError> {
    let mut issues: Vec<String> = Vec::new();
    let idem = match b.get("idempotency_key") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let n = s.chars().count();
            if n < 8 {
                issues.push("idempotency_key: Too small: expected string to have >=8 characters".into());
            } else if n > 64 {
                issues.push("idempotency_key: Too big: expected string to have <=64 characters".into());
            }
            Some(s.clone())
        }
        _ => {
            issues.push("idempotency_key: Invalid input: expected string".into());
            None
        }
    };
    let customer_id = match b.get("customer_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if is_hex24(s) => Some(s.clone()),
        _ => {
            issues.push("customer_id: Invalid customer ID".into());
            None
        }
    };
    let discount = match strict_num(b.get("discount")) {
        Some(d) if d >= 0.0 => d,
        Some(_) => {
            issues.push("discount: Too small: expected number to be >=0".into());
            0.0
        }
        None => {
            issues.push("discount: Invalid input: expected number, received undefined".into());
            0.0
        }
    };
    let payment_method = match b.get("payment_method").and_then(|v| v.as_str()) {
        Some(m) if ["CASH", "CARD", "UPI", "OTHER"].contains(&m) => m.to_string(),
        _ => {
            issues.push("payment_method: Invalid option: expected one of \"CASH\"|\"CARD\"|\"UPI\"|\"OTHER\"".into());
            String::new()
        }
    };
    let mut items = Vec::new();
    match b.get("items").and_then(|v| v.as_array()) {
        None => issues.push("items: Invalid input: expected array, received undefined".into()),
        Some(a) if a.is_empty() => issues.push("items: Cart cannot be empty".into()),
        Some(a) if a.len() > 100 => issues.push("items: Too big: expected array to have <=100 items".into()),
        Some(a) => {
            for (i, it) in a.iter().enumerate() {
                let hex = |k: &str, msg: &str, issues: &mut Vec<String>| match it.get(k).and_then(|v| v.as_str()) {
                    Some(s) if is_hex24(s) => s.to_string(),
                    _ => {
                        issues.push(format!("items.{i}.{k}: {msg}"));
                        String::new()
                    }
                };
                let product_id = hex("product_id", "Invalid product ID", &mut issues);
                let batch_id = hex("batch_id", "Invalid batch ID", &mut issues);
                let qty = match strict_num(it.get("qty")) {
                    Some(q) if q > 0.0 => q,
                    Some(_) => {
                        issues.push(format!("items.{i}.qty: Too small: expected number to be >0"));
                        0.0
                    }
                    None => {
                        issues.push(format!("items.{i}.qty: Invalid input: expected number, received undefined"));
                        0.0
                    }
                };
                let disc = match it.get("discount") {
                    None | Some(Value::Null) => 0.0,
                    v => match strict_num(v) {
                        Some(d) if (0.0..=100.0).contains(&d) => d,
                        Some(d) if d < 0.0 => {
                            issues.push(format!("items.{i}.discount: Too small: expected number to be >=0"));
                            0.0
                        }
                        Some(_) => {
                            issues.push(format!("items.{i}.discount: Too big: expected number to be <=100"));
                            0.0
                        }
                        None => {
                            issues.push(format!("items.{i}.discount: Invalid input: expected number"));
                            0.0
                        }
                    },
                };
                items.push(SaleItem { product_id, batch_id, qty, discount: disc });
            }
        }
    }
    if !issues.is_empty() {
        return Err(ApiError::validation(issues.join(", ")));
    }
    Ok(SaleInput { idempotency_key: idem, customer_id, discount, payment_method, items })
}

/// sha256 over a fixed-order JSON of everything that is billed (everything except the key itself).
fn fingerprint(d: &SaleInput) -> String {
    let items: Vec<Value> = d
        .items
        .iter()
        .map(|i| json!({ "product_id": i.product_id, "batch_id": i.batch_id, "qty": i.qty, "discount": i.discount }))
        .collect();
    let billable = json!({ "customer_id": d.customer_id, "discount": d.discount, "payment_method": d.payment_method, "items": items });
    hex::encode(Sha256::digest(billable.to_string().as_bytes()))
}

fn bad(msg: impl Into<String>) -> ApiError {
    ApiError::bad_request(msg)
}

/// Makes sure this year's invoice counter exists, seeded from any invoices created before it did.
fn ensure_counter(conn: &Connection, year: &str) -> rusqlite::Result<String> {
    let id = format!("invoice_{year}");
    let prefix = format!("INV-{year}-");
    conn.execute(
        "INSERT OR IGNORE INTO counters (id, seq) VALUES (?1, COALESCE((SELECT MAX(CAST(substr(invoice_no, ?3) AS INTEGER)) FROM sales WHERE invoice_no LIKE ?2 || '%'), 0))",
        params![id, prefix, prefix.len() as i64 + 1],
    )?;
    Ok(id)
}

fn duplicate_or_conflict(existing: &Value, fp: &str) -> ApiResult {
    if existing["idempotency_fingerprint"].as_str() != Some(fp) {
        return Err(ApiError::conflict("This checkout was already submitted with different details. It may have gone through — check Invoices before starting a new sale."));
    }
    ok(json!({ "success": true, "sale_id": existing["_id"], "invoice_no": existing["invoice_no"], "total": existing["total"], "duplicate": true }))
}

fn sell(conn: &mut Connection, req: &Req) -> ApiResult {
    let user = req.require_any(&[("POS", "CREATE"), ("SALES", "CREATE")])?;
    let data = parse_sale(&req.body)?;
    let fp = fingerprint(&data);
    let today = util::store_today(conn);
    let year = &today[..4];

    // One immediate transaction for the whole sale: any error below rolls everything back, so a failed
    // sale never burns an invoice number or leaves half-applied stock.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    if let Some(key) = &data.idempotency_key {
        if let Some(ex) = db::query_one(&tx, "SELECT _id, invoice_no, total, idempotency_fingerprint FROM sales WHERE idempotency_key = ?", &[key])? {
            return duplicate_or_conflict(&ex, &fp);
        }
    }
    if let Some(cid) = &data.customer_id {
        if db::count(&tx, "SELECT count(*) FROM customers WHERE _id = ?", &[cid])? == 0 {
            return Err(bad("Customer not found"));
        }
    }

    let mut products: HashMap<String, (String, String)> = HashMap::new(); // id -> (name, status)
    for it in &data.items {
        if products.contains_key(&it.product_id) {
            continue;
        }
        let p = db::query_one(&tx, "SELECT name, status FROM products WHERE _id = ?", &[&it.product_id])?
            .ok_or_else(|| bad("A medicine in the cart no longer exists. Remove it and try again."))?;
        let (name, status) = (p["name"].as_str().unwrap_or("").to_string(), p["status"].as_str().unwrap_or("").to_string());
        if status != "ACTIVE" {
            return Err(bad(format!("{name} is inactive and can't be sold.")));
        }
        products.insert(it.product_id.clone(), (name, status));
    }

    let mut batches: HashMap<String, Value> = HashMap::new();
    let mut requested: Vec<(String, f64)> = Vec::new(); // first-seen order, qty summed per batch
    for it in &data.items {
        let name = &products[&it.product_id].0;
        if !batches.contains_key(&it.batch_id) {
            if let Some(b) = db::query_one(&tx, "SELECT * FROM batches WHERE _id = ?", &[&it.batch_id])? {
                batches.insert(it.batch_id.clone(), b);
            }
        }
        let batch = batches.get(&it.batch_id).ok_or_else(|| bad(format!("A batch of {name} no longer exists. Search for it again.")))?;
        if batch["product_id"].as_str() != Some(it.product_id.as_str()) {
            return Err(bad("Selected batch does not belong to the selected product"));
        }
        let number = batch["batch_number"].as_str().unwrap_or("");
        if util::is_expired(batch["expiry_date"].as_str(), &today) {
            return Err(bad(format!("Batch #{number} of {name} has expired and can't be sold.")));
        }
        if !(batch["selling_price"].as_f64().unwrap_or(0.0) > 0.0) {
            return Err(bad(format!("{name} (batch #{number}) has no selling price set.")));
        }
        match requested.iter_mut().find(|(id, _)| *id == it.batch_id) {
            Some(r) => r.1 += it.qty,
            None => requested.push((it.batch_id.clone(), it.qty)),
        }
    }
    for (batch_id, qty) in &requested {
        let b = &batches[batch_id];
        let avail = b["qty_available"].as_f64().unwrap_or(0.0);
        if avail < *qty {
            let name = &products[b["product_id"].as_str().unwrap_or("")].0;
            return Err(bad(format!("Insufficient stock for {name}: only {} left, {} requested.", fmt_num(avail), fmt_num(*qty))));
        }
    }

    // The qty filter is the real guard against overselling.
    for (batch_id, qty) in &requested {
        let n = tx.execute("UPDATE batches SET qty_available = qty_available - ?1 WHERE _id = ?2 AND qty_available >= ?1", params![qty, batch_id])?;
        if n != 1 {
            return Err(bad("Stock changed while you were checking out. Please review the cart and try again."));
        }
    }

    // Inside the transaction so a failed sale never burns an invoice number (no gaps in the sequence)
    let counter_id = ensure_counter(&tx, year)?;
    tx.execute("UPDATE counters SET seq = seq + 1 WHERE id = ?", [&counter_id])?;
    let seq: i64 = tx.query_row("SELECT seq FROM counters WHERE id = ?", [&counter_id], |r| r.get(0))?;
    let invoice_no = format!("INV-{year}-{seq:04}");

    let now = util::now_iso();
    let mut remaining: HashMap<String, f64> = batches.iter().map(|(k, b)| (k.clone(), b["qty_available"].as_f64().unwrap_or(0.0))).collect();
    let mut lines: Vec<f64> = Vec::new();
    let mut rows: Vec<(SaleItemRow, f64, f64)> = Vec::new(); // (row, before, after)
    for it in &data.items {
        let b = &batches[&it.batch_id];
        let price = b["selling_price"].as_f64().unwrap_or(0.0);
        let cost = b["cost_price"].as_f64().unwrap_or(0.0);
        let line = line_amount(price, it.qty, it.discount);
        lines.push(line);
        let before = remaining[&it.batch_id];
        remaining.insert(it.batch_id.clone(), before - it.qty);
        rows.push((SaleItemRow { product_id: &it.product_id, batch_id: &it.batch_id, qty: it.qty, price, cost, discount: it.discount, profit: util::round2(line - cost * it.qty) }, before, before - it.qty));
    }
    let (subtotal, discount, tax, total) = totals_from_discount(&lines, data.discount);
    if discount > subtotal + 0.005 {
        return Err(bad(format!("Discount ({}) cannot exceed subtotal ({})", fmt_num(discount), fmt_num(subtotal))));
    }

    let sale_id = util::new_id();
    tx.execute(
        "INSERT INTO sales (_id, invoice_no, customer_id, subtotal, tax, discount, total, payment_method, created_by, idempotency_key, idempotency_fingerprint, created_at)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        params![sale_id, invoice_no, data.customer_id, subtotal, tax, discount, total, data.payment_method, user.id,
                data.idempotency_key, data.idempotency_key.as_ref().map(|_| fp.as_str()), now],
    )?;
    for (r, before, after) in &rows {
        tx.execute(
            "INSERT INTO sale_items (_id, sale_id, product_id, batch_id, qty, price, cost_price, discount, profit) VALUES (?,?,?,?,?,?,?,?,?)",
            params![util::new_id(), sale_id, r.product_id, r.batch_id, r.qty, r.price, r.cost, r.discount, r.profit],
        )?;
        tx.execute(
            "INSERT INTO stock_movements (_id, product_id, batch_id, movement_type, quantity, before_qty, after_qty, notes, created_by, created_at)
             VALUES (?,?,?,'SALE',?,?,?,?,?,?)",
            params![util::new_id(), r.product_id, r.batch_id, -r.qty, before, after, format!("Sold on invoice {invoice_no}"), user.id, now],
        )?;
    }
    if let Some(cid) = &data.customer_id {
        tx.execute(
            "UPDATE customers SET lifetime_spending = ROUND(lifetime_spending + ?1, 2), last_visit = ?2 WHERE _id = ?3",
            params![total, now, cid],
        )?;
    }
    tx.commit()?;

    audit::log(conn, req, "SALE", "POS", None, Some(&json!({ "sale_id": sale_id, "invoice_no": invoice_no, "items_count": data.items.len() })));
    created(json!({ "success": true, "sale_id": sale_id, "invoice_no": invoice_no, "total": total }))
}

struct SaleItemRow<'a> {
    product_id: &'a str,
    batch_id: &'a str,
    qty: f64,
    price: f64,
    cost: f64,
    discount: f64,
    profit: f64,
}

// ---------------------------------------------------------------- invoices
fn is_day(s: &str) -> bool {
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() && s.len() == 10
}

fn list_invoices(conn: &Connection, req: &Req) -> ApiResult {
    req.require_any(&VIEW_PERMS)?;
    let q: String = req.q("q").unwrap_or("").trim().chars().take(100).collect();
    let start = req.q("startDate").unwrap_or("").trim();
    let end = req.q("endDate").unwrap_or("").trim();
    let page = req.q("page").and_then(|s| s.trim().parse::<i64>().ok()).filter(|p| *p != 0).map_or(1, |p| p.max(1));
    let limit = req.q("limit").and_then(|s| s.trim().parse::<i64>().ok()).filter(|p| *p != 0).map_or(50, |l| l.clamp(1, 100));
    if (!start.is_empty() && !is_day(start)) || (!end.is_empty() && !is_day(end)) {
        return Err(bad("Dates must be in YYYY-MM-DD format"));
    }

    let mut wh = String::from("1=1");
    let mut args: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if !start.is_empty() {
        wh.push_str(" AND s.created_at >= ?");
        args.push(Box::new(super::inventory::day_bound(conn, start, false)));
    }
    if !end.is_empty() {
        wh.push_str(" AND s.created_at <= ?");
        args.push(Box::new(super::inventory::day_bound(conn, end, true)));
    }
    if !q.is_empty() {
        wh.push_str(" AND (s.invoice_no LIKE ? ESCAPE '\\' OR s.payment_method LIKE ? ESCAPE '\\')");
        let pat = format!("%{}%", util::escape_like(&q));
        args.push(Box::new(pat.clone()));
        args.push(Box::new(pat));
    }
    let refs: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|a| a.as_ref()).collect();
    let total = db::count(conn, &format!("SELECT count(*) FROM sales s WHERE {wh}"), &refs)?;
    args.push(Box::new(limit));
    args.push(Box::new((page - 1).saturating_mul(limit)));
    let refs: Vec<&dyn rusqlite::types::ToSql> = args.iter().map(|a| a.as_ref()).collect();
    let invoices = db::query_all(
        conn,
        &format!(
            "SELECT s._id, s.invoice_no, s.customer_id, s.subtotal, s.tax, s.discount, s.total, s.payment_method, s.created_by, s.created_at,
                    COALESCE(c.name, 'Walk-in Customer') AS customer_name
             FROM sales s LEFT JOIN customers c ON c._id = s.customer_id
             WHERE {wh} ORDER BY s.created_at DESC, s._id DESC LIMIT ? OFFSET ?"
        ),
        &refs,
    )?;
    ok(json!({ "invoices": invoices, "total": total, "page": page, "limit": limit, "totalPages": (total + limit - 1) / limit }))
}

struct Invoice {
    sale: Value,
    items: Vec<Value>,
    store: Value,
    customer: Option<Value>,
}

/// Loads a sale by 24-hex id or invoice number; `with_cost` keeps cost_price/profit (never sent to the UI).
fn load_invoice(conn: &Connection, id: &str, with_cost: bool) -> Result<Invoice, ApiError> {
    let by = if is_hex24(id) { "_id" } else { "invoice_no" };
    let sale = db::query_one(
        conn,
        &format!("SELECT _id, invoice_no, customer_id, subtotal, tax, discount, total, payment_method, created_by, created_at FROM sales WHERE {by} = ?"),
        &[&id],
    )?
    .ok_or_else(|| ApiError::not_found("Invoice not found"))?;
    let sale_id = sale["_id"].as_str().unwrap_or("").to_string();
    let cost_cols = if with_cost { ", si.cost_price, si.profit" } else { "" };
    let items = db::query_all(
        conn,
        &format!(
            "SELECT si._id, si.sale_id, si.product_id, si.batch_id, si.qty, si.price, si.discount{cost_cols},
                    COALESCE(p.name, 'Medicine Item') AS name, COALESCE(p.generic_name, '') AS generic_name,
                    COALESCE(p.dosage_form, '') AS dosage_form, COALESCE(p.unit_of_measure, 'unit') AS unit_of_measure,
                    COALESCE(b.batch_number, 'N/A') AS batch_number, COALESCE(b.expiry_date, '') AS expiry_date
             FROM sale_items si LEFT JOIN products p ON p._id = si.product_id LEFT JOIN batches b ON b._id = si.batch_id
             WHERE si.sale_id = ? ORDER BY si.rowid"
        ),
        &[&sale_id],
    )?;
    let customer = match sale["customer_id"].as_str() {
        Some(cid) => db::query_one(conn, "SELECT name, phone, email, 1 AS _x FROM customers WHERE _id = ?", &[&cid])?.map(|mut c| {
            c.as_object_mut().map(|o| o.remove("_x"));
            c
        }),
        None => None,
    };
    Ok(Invoice { sale, items, store: store_info(conn)?, customer })
}

/// Receipt header data. Phone/address only exist if a later migration added them to the store row.
fn store_info(conn: &Connection) -> rusqlite::Result<Value> {
    let has = |c: &str| db::count(conn, "SELECT count(*) FROM pragma_table_info('store') WHERE name = ?", &[&c]).map(|n| n > 0);
    let extra = format!(
        "{}, {}",
        if has("phone")? { "phone" } else { "NULL AS phone" },
        if has("address")? { "address" } else { "NULL AS address" }
    );
    let t = db::query_one(conn, &format!("SELECT business_name, country, currency, timezone, {extra} FROM store WHERE id='local'"), &[])?;
    Ok(match t {
        Some(t) => {
            let s = |k: &str, d: &str| t[k].as_str().filter(|s| !s.is_empty()).unwrap_or(d).to_string();
            json!({ "business_name": s("business_name", "Pharmacy Store"), "country": s("country", ""), "currency": s("currency", "$"),
                    "phone": s("phone", ""), "address": s("address", ""), "timezone": t["timezone"] })
        }
        None => json!({ "business_name": "Medishelf POS", "currency": "$" }),
    })
}

fn invoice_detail(conn: &Connection, req: &Req, id: &str) -> ApiResult {
    req.require_any(&VIEW_PERMS)?;
    let inv = load_invoice(conn, id, false)?;
    let mut store = inv.store;
    store.as_object_mut().map(|o: &mut Map<String, Value>| o.remove("timezone"));
    ok(json!({ "sale": inv.sale, "items": inv.items, "tenant": store, "customer": inv.customer }))
}

fn invoice_pdf(conn: &Connection, req: &Req, id: &str) -> ApiResult {
    req.require_any(&VIEW_PERMS)?;
    let inv = load_invoice(conn, id, false)?;
    let s = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    let n = |v: &Value, k: &str| v[k].as_f64().unwrap_or(0.0);
    let tz: chrono_tz::Tz = inv.store["timezone"].as_str().and_then(|t| t.parse().ok()).unwrap_or(chrono_tz::UTC);
    let date = chrono::DateTime::parse_from_rfc3339(inv.sale["created_at"].as_str().unwrap_or(""))
        .map(|d| d.with_timezone(&tz).format("%-m/%-d/%y, %-I:%M %p").to_string())
        .unwrap_or_default();
    let receipt = pdf::Receipt {
        store_name: s(&inv.store, "business_name"),
        address: s(&inv.store, "address"),
        phone: s(&inv.store, "phone"),
        currency: s(&inv.store, "currency"),
        invoice_no: s(&inv.sale, "invoice_no"),
        date,
        customer: inv.customer.as_ref().map(|c| {
            let phone = s(c, "phone");
            format!("{}{}", s(c, "name"), if phone.is_empty() { String::new() } else { format!(" ({phone})") })
        }),
        items: inv
            .items
            .iter()
            .map(|i| pdf::ReceiptItem {
                name: s(i, "name"),
                qty: n(i, "qty"),
                price: n(i, "price"),
                discount: n(i, "discount"),
                line_total: line_amount(n(i, "price"), n(i, "qty"), n(i, "discount")), // same rounding the sale was billed with
                batch_number: s(i, "batch_number"),
            })
            .collect(),
        subtotal: n(&inv.sale, "subtotal"),
        discount: n(&inv.sale, "discount"),
        tax: n(&inv.sale, "tax"),
        total: n(&inv.sale, "total"),
        payment_method: s(&inv.sale, "payment_method"),
    };
    let bytes = pdf::render(&receipt).map_err(|e| ApiError::internal("pos.invoice_pdf", &e))?;
    let safe: String = s(&inv.sale, "invoice_no").chars().map(|c| if c.is_ascii_alphanumeric() || "_.-".contains(c) { c } else { '_' }).collect();
    Ok(Resp::Binary { bytes, content_type: "application/pdf".into(), filename: format!("receipt_{safe}.pdf") })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;

    struct Fx {
        conn: Connection,
        owner: SessionUser,
        product: String,
        batch: String,
    }

    fn fx() -> Fx {
        let conn = db::test_conn();
        let owner = auth::test_session(&conn);
        let now = util::now_iso();
        conn.execute("INSERT INTO categories (_id,name,created_at) VALUES ('c1','Tabs',?)", [&now]).unwrap();
        conn.execute("INSERT INTO manufacturers (_id,name,created_at) VALUES ('m1','Acme',?)", [&now]).unwrap();
        let (product, batch) = (util::new_id(), util::new_id());
        conn.execute(
            "INSERT INTO products (_id,name,barcode,category_id,manufacturer_id,unit_of_measure,created_at) VALUES (?, 'Paracetamol 500mg', '8901', 'c1','m1','strip',?)",
            params![product, now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO batches (_id,product_id,batch_number,qty_available,cost_price,selling_price,expiry_date,created_at) VALUES (?,?,'B1',10,4,10.05,'2999-01-01',?)",
            params![batch, product, now],
        )
        .unwrap();
        Fx { conn, owner, product, batch }
    }

    fn sell_body(f: &Fx, qty: f64, discount: f64) -> Value {
        json!({ "discount": discount, "payment_method": "CASH", "items": [{ "product_id": f.product, "batch_id": f.batch, "qty": qty, "discount": 0 }] })
    }

    fn run(f: &mut Fx, method: &str, path: &str, body: Value, q: &[(&str, &str)]) -> ApiResult {
        let mut r = Req::new(method, path, body).with_session(f.owner.clone());
        for (k, v) in q {
            r = r.with_query(k, v);
        }
        handle(&mut f.conn, &r).unwrap()
    }

    fn json_of(r: ApiResult) -> Value {
        match r.unwrap() {
            Resp::Json { body, .. } => body,
            _ => panic!("binary"),
        }
    }

    fn stock(f: &Fx) -> f64 {
        f.conn.query_row("SELECT qty_available FROM batches WHERE _id=?", [&f.batch], |r| r.get(0)).unwrap()
    }

    #[test]
    fn totals_round_like_the_legacy_math() {
        // 3 x 10.05 = 30.15 ; 5% of 30.15 = 1.5075 -> 1.51 ; total 31.66
        assert_eq!(totals_from_discount(&[line_amount(10.05, 3.0, 0.0)], 0.0), (30.15, 0.0, 1.51, 31.66));
        // 1448.56 - 144.86 must not shift the tax by a cent
        let (s, d, t, tot) = totals_from_discount(&[1448.56], 144.86);
        assert_eq!((s, d, t, tot), (1448.56, 144.86, 65.19, 1368.89));
        assert_eq!(line_amount(9.99, 3.0, 10.0), 26.97);
    }

    #[test]
    fn sale_updates_stock_ledger_customer_and_numbers_gaplessly() {
        let mut f = fx();
        let year = &util::store_today(&f.conn)[..4].to_string();
        f.conn.execute("INSERT INTO customers (_id,customer_id,name,created_at) VALUES ('cu1','C-1','Asha',?)", [util::now_iso()]).unwrap();
        // existing invoice from before counters: counter must be seeded from it
        f.conn.execute("INSERT INTO sales (_id,invoice_no,subtotal,tax,discount,total,payment_method,created_at) VALUES ('s0',?, 1,0,0,1,'CASH',?)", params![format!("INV-{year}-0041"), util::now_iso()]).unwrap();

        let mut body = sell_body(&f, 3.0, 0.0);
        body["customer_id"] = json!("a".repeat(24));
        assert_eq!(run(&mut f, "POST", "/api/pos/sell", body.clone(), &[]).unwrap_err().message, "Customer not found");
        f.conn.execute("UPDATE customers SET _id = ? WHERE _id='cu1'", ["a".repeat(24)]).unwrap();
        let r = json_of(run(&mut f, "POST", "/api/pos/sell", body, &[]));
        assert_eq!(r["invoice_no"], format!("INV-{year}-0042"));
        assert_eq!(r["total"], 31.66);
        assert_eq!(stock(&f), 7.0);
        let (spent, visit): (f64, Option<String>) = f.conn.query_row("SELECT lifetime_spending, last_visit FROM customers", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!(spent, 31.66);
        assert!(visit.is_some());
        let (cost, profit): (f64, f64) = f.conn.query_row("SELECT cost_price, profit FROM sale_items", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
        assert_eq!((cost, profit), (4.0, 18.15));
        let (q, b, a): (f64, f64, f64) = f.conn.query_row("SELECT quantity, before_qty, after_qty FROM stock_movements WHERE movement_type='SALE'", [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
        assert_eq!((q, b, a), (-3.0, 10.0, 7.0));
        assert_eq!(db::count(&f.conn, "SELECT count(*) FROM audit_logs WHERE action='SALE'", &[]).unwrap(), 1);

        // a failed sale must not burn a number; the next good one is 0043
        assert!({ let b = sell_body(&f, 99.0, 0.0); run(&mut f, "POST", "/api/pos/sell", b, &[]) }.is_err());
        let r = json_of({ let b = sell_body(&f, 1.0, 0.0); run(&mut f, "POST", "/api/pos/sell", b, &[]) });
        assert_eq!(r["invoice_no"], format!("INV-{year}-0043"));
        assert_eq!(stock(&f), 6.0);
    }

    #[test]
    fn sale_rejections_leave_state_untouched() {
        let mut f = fx();
        let e = { let b = sell_body(&f, 11.0, 0.0); run(&mut f, "POST", "/api/pos/sell", b, &[]) }.unwrap_err();
        assert_eq!((e.status, e.message.as_str()), (400, "Insufficient stock for Paracetamol 500mg: only 10 left, 11 requested."));
        // discount larger than the subtotal (2 x 10.05 = 20.1)
        let e = { let b = sell_body(&f, 2.0, 25.0); run(&mut f, "POST", "/api/pos/sell", b, &[]) }.unwrap_err();
        assert_eq!(e.message, "Discount (25) cannot exceed subtotal (20.1)");
        assert_eq!(stock(&f), 10.0);
        assert_eq!(db::count(&f.conn, "SELECT count(*) FROM sales", &[]).unwrap(), 0);
        // the counter (and its seeding) rolled back with the failed sale
        assert_eq!(db::count(&f.conn, "SELECT count(*) FROM counters", &[]).unwrap(), 0);
        // expired batch
        f.conn.execute("UPDATE batches SET expiry_date='2000-01-01'", []).unwrap();
        let e = { let b = sell_body(&f, 1.0, 0.0); run(&mut f, "POST", "/api/pos/sell", b, &[]) }.unwrap_err();
        assert_eq!(e.message, "Batch #B1 of Paracetamol 500mg has expired and can't be sold.");
        // validation + permission
        let e = run(&mut f, "POST", "/api/pos/sell", json!({"items": [], "payment_method": "X"}), &[]).unwrap_err();
        assert!(e.message.starts_with("Validation failed: discount:") && e.message.contains("items: Cart cannot be empty"));
        let mut s = f.owner.clone();
        s.role = "CUSTOM".into();
        let r = Req::new("POST", "/api/pos/sell", sell_body(&f, 1.0, 0.0)).with_session(s);
        assert_eq!(handle(&mut f.conn, &r).unwrap().unwrap_err().status, 403);
    }

    #[test]
    fn idempotent_retry_and_fingerprint_conflict() {
        let mut f = fx();
        let mut body = sell_body(&f, 2.0, 0.0);
        body["idempotency_key"] = json!("key-12345678");
        let first = json_of(run(&mut f, "POST", "/api/pos/sell", body.clone(), &[]));
        let again = json_of(run(&mut f, "POST", "/api/pos/sell", body.clone(), &[]));
        assert_eq!(again["duplicate"], true);
        assert_eq!(again["invoice_no"], first["invoice_no"]);
        assert_eq!(again["sale_id"], first["sale_id"]);
        assert_eq!(stock(&f), 8.0);
        let mut other = sell_body(&f, 5.0, 0.0);
        other["idempotency_key"] = json!("key-12345678");
        assert_eq!(run(&mut f, "POST", "/api/pos/sell", other, &[]).unwrap_err().status, 409);
        assert_eq!(stock(&f), 8.0);
    }

    #[test]
    fn hostile_paging_and_long_pdf_text() {
        let mut f = fx();
        let long = "W".repeat(300);
        f.conn.execute("UPDATE products SET name=?", [&long]).unwrap();
        f.conn.execute("UPDATE store SET business_name=?, address=? WHERE id='local'", [&long, &long]).ok();
        let sold = json_of({ let b = sell_body(&f, 1.0, 0.0); run(&mut f, "POST", "/api/pos/sell", b, &[]) });
        // i64::MAX page must not overflow the OFFSET maths
        let l = json_of(run(&mut f, "GET", "/api/pos/invoices", json!(null), &[("page", "9223372036854775807"), ("limit", "100")]));
        assert_eq!(l["invoices"].as_array().unwrap().len(), 0);
        let id = sold["sale_id"].as_str().unwrap();
        assert!(matches!(run(&mut f, "GET", &format!("/api/pos/invoices/{id}/pdf"), json!(null), &[]).unwrap(), Resp::Binary { .. }));
    }

    #[test]
    fn search_invoices_and_pdf() {
        let mut f = fx();
        let hits = json_of(run(&mut f, "GET", "/api/pos/search", json!(null), &[("q", "para 500")]));
        assert_eq!(hits[0]["batches"][0]["batch_number"], "B1");
        assert!(hits[0]["batches"][0].get("cost_price").is_none());
        assert_eq!(hits[0]["requires_prescription"], false);
        let hits = json_of(run(&mut f, "GET", "/api/pos/search", json!(null), &[("q", "8901")]));
        assert_eq!(hits.as_array().unwrap().len(), 1);
        f.conn.execute("UPDATE batches SET expiry_date='2000-01-01'", []).unwrap();
        let hits = json_of(run(&mut f, "GET", "/api/pos/search", json!(null), &[("q", "para")]));
        assert_eq!((hits[0]["batches"].as_array().unwrap().len(), hits[0]["expired_batches"].as_i64()), (0, Some(1)));
        f.conn.execute("UPDATE batches SET expiry_date='2999-01-01'", []).unwrap();

        let sold = json_of({ let b = sell_body(&f, 2.0, 1.0); run(&mut f, "POST", "/api/pos/sell", b, &[]) });
        let list = json_of(run(&mut f, "GET", "/api/pos/invoices", json!(null), &[("q", "inv-")]));
        assert_eq!((list["total"].as_i64(), list["invoices"][0]["customer_name"].as_str()), (Some(1), Some("Walk-in Customer")));
        assert!(list["invoices"][0].get("idempotency_key").is_none());
        let e = run(&mut f, "GET", "/api/pos/invoices", json!(null), &[("startDate", "2024-13-45")]).unwrap_err();
        assert_eq!(e.message, "Dates must be in YYYY-MM-DD format");

        let by_no = sold["invoice_no"].as_str().unwrap().to_string();
        let d = json_of(run(&mut f, "GET", &format!("/api/pos/invoices/{by_no}"), json!(null), &[]));
        assert_eq!(d["sale"]["_id"], sold["sale_id"]);
        assert_eq!(d["items"][0]["name"], "Paracetamol 500mg");
        assert!(d["items"][0].get("cost_price").is_none());
        assert_eq!(run(&mut f, "GET", "/api/pos/invoices/nope", json!(null), &[]).unwrap_err().status, 404);

        let id = sold["sale_id"].as_str().unwrap();
        match run(&mut f, "GET", &format!("/api/pos/invoices/{id}/pdf"), json!(null), &[]).unwrap() {
            Resp::Binary { bytes, content_type, filename } => {
                assert!(bytes.starts_with(b"%PDF"));
                assert_eq!(content_type, "application/pdf");
                assert_eq!(filename, format!("receipt_{by_no}.pdf"));
            }
            _ => panic!("expected binary"),
        }
    }
}
