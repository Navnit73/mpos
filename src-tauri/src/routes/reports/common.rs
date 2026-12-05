//! Shared building blocks for the report routes and the dashboard: store-timezone date ranges, pagination,
//! and one definition of line revenue / COGS / profit (port of legacy/lib/reports/common.ts).
#![allow(dead_code)]
use crate::api::*;
use crate::util::round2;
use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, TimeZone, Utc};
use chrono_tz::Tz;
use rusqlite::{types::ToSql, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

pub const MAX_EXPORT_ROWS: usize = 10000;
const MAX_PAGE_SIZE: i64 = 100;
const ISO: &str = "%Y-%m-%dT%H:%M:%S%.3fZ";

pub fn store_tz(conn: &Connection) -> Tz {
    let tz: Option<String> = conn.query_row("SELECT timezone FROM store WHERE id='local'", [], |r| r.get(0)).ok().flatten();
    tz.and_then(|t| t.parse().ok()).unwrap_or(chrono_tz::UTC)
}

pub fn today_in(tz: Tz) -> NaiveDate {
    Utc::now().with_timezone(&tz).date_naive()
}

pub fn ds(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

pub fn shift(d: NaiveDate, days: i64) -> NaiveDate {
    d + Duration::days(days)
}

pub fn month_start(d: NaiveDate) -> NaiveDate {
    d.with_day0(0).unwrap()
}

pub fn month_end(d: NaiveDate) -> NaiveDate {
    let next = if d.month0() == 11 { NaiveDate::from_ymd_opt(d.year() + 1, 1, 1) } else { NaiveDate::from_ymd_opt(d.year(), d.month() + 1, 1) };
    next.unwrap() - Duration::days(1)
}

/// Store-local midnight of `d` as an ISO UTC string (same text format the database stores).
pub fn local_midnight_iso(d: NaiveDate, tz: Tz) -> String {
    let naive: NaiveDateTime = d.and_hms_opt(0, 0, 0).unwrap();
    // A midnight skipped by a DST jump (e.g. America/Santiago) starts the day at the first real instant after the gap.
    let utc = tz
        .from_local_datetime(&naive)
        .earliest()
        .or_else(|| tz.from_local_datetime(&(naive + Duration::hours(1))).earliest())
        .or_else(|| tz.from_local_datetime(&(naive + Duration::hours(2))).earliest())
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.from_utc_datetime(&naive));
    utc.format(ISO).to_string()
}

pub struct Range {
    pub from: NaiveDate,
    pub to: NaiveDate,
    /// Inclusive start instant (ISO UTC) and exclusive end instant.
    pub start: String,
    pub end: String,
}

/// dateRange / startDate / endDate as calendar days in the store's timezone. A custom range is rejected
/// when it spans `custom_limit` days or more.
pub fn resolve_range(req: &Req, tz: Tz, default_range: &str, custom_limit: i64, today: NaiveDate) -> Result<Range, ApiError> {
    let date_range = req.q("dateRange").filter(|s| !s.is_empty()).unwrap_or(default_range);
    let (from, to) = if date_range == "custom" {
        let parse = |k: &str| {
            let s = req.q(k).unwrap_or("");
            let ok = s.len() == 10 && s.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
            if ok { NaiveDate::parse_from_str(s, "%Y-%m-%d").ok() } else { None }
        };
        match (parse("startDate"), parse("endDate")) {
            (Some(s), Some(e)) if s <= e && (e - s).num_days() < custom_limit => (s, e),
            _ => return Err(ApiError::bad_request("Choose a valid date range of up to 366 days.")),
        }
    } else {
        match date_range {
            "today" => (today, today),
            "yesterday" => (shift(today, -1), shift(today, -1)),
            "7days" => (shift(today, -6), today),
            "thisMonth" => (month_start(today), month_end(today)),
            "lastMonth" => {
                let last = month_start(today) - Duration::days(1);
                (month_start(last), month_end(last))
            }
            _ => (shift(today, -29), today),
        }
    };
    Ok(Range { from, to, start: local_midnight_iso(from, tz), end: local_midnight_iso(shift(to, 1), tz) })
}

pub fn each_day(from: NaiveDate, to: NaiveDate) -> Vec<NaiveDate> {
    let mut v = Vec::new();
    let mut d = from;
    while d <= to {
        v.push(d);
        d = shift(d, 1);
    }
    v
}

/// Store-local view of a stored ISO UTC timestamp.
pub fn local(created_at: &str, tz: Tz) -> Option<DateTime<Tz>> {
    DateTime::parse_from_rfc3339(created_at).ok().map(|t| t.with_timezone(&tz))
}

/// JS `parseInt(s, 10)`: leading integer or None (NaN).
fn js_parse_int(s: &str) -> Option<i64> {
    let t = s.trim_start();
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<i64>().ok().map(|n| if neg { -n } else { n })
}

pub struct Page {
    pub page: i64,
    pub limit: i64,
    pub skip: usize,
    pub export: bool,
}

pub fn parse_pagination(req: &Req) -> Page {
    let page = js_parse_int(req.q("page").filter(|s| !s.is_empty()).unwrap_or("1")).filter(|p| *p > 0).map_or(1, |p| p.min(100000));
    let limit = js_parse_int(req.q("limit").filter(|s| !s.is_empty()).unwrap_or("20")).filter(|l| *l > 0).map_or(20, |l| l.min(MAX_PAGE_SIZE));
    Page { page, limit, skip: ((page - 1) * limit) as usize, export: req.q("export") == Some("true") }
}

pub fn pagination_meta(total: usize, page: i64, limit: i64) -> Value {
    json!({ "total": total, "page": page, "limit": limit, "totalPages": (total as f64 / limit as f64).ceil() as i64 })
}

/// Rows of the requested page (or the capped export set).
pub fn slice_page<T: Clone>(rows: &[T], p: &Page) -> Vec<T> {
    if p.export {
        rows.iter().take(MAX_EXPORT_ROWS).cloned().collect()
    } else {
        rows.iter().skip(p.skip).take(p.limit as usize).cloned().collect()
    }
}

/// Trimmed search text, capped at 100 chars (matched as a literal, case-insensitive substring).
pub fn parse_search(req: &Req, key: &str) -> String {
    req.q(key).unwrap_or("").trim().chars().take(100).collect()
}

pub fn contains_ci(hay: &Option<String>, needle_lower: &str) -> bool {
    hay.as_deref().map_or(false, |h| h.to_lowercase().contains(needle_lower))
}

pub fn margin_pct(profit: f64, revenue: f64) -> f64 {
    if revenue > 0.0 { round2(profit / revenue * 100.0) } else { 0.0 }
}

/// Whole numbers serialise as integers (quantities), others as floats.
pub fn num(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 1e15 { json!(f as i64) } else { json!(f) }
}

pub fn hour_label(h: u32) -> String {
    match h {
        0 => "12 AM".into(),
        1..=11 => format!("{h} AM"),
        12 => "12 PM".into(),
        _ => format!("{} PM", h - 12),
    }
}

/// 8 AM-10 PM by default, widened so early/late sales aren't dropped. Values are (revenue, orders).
pub fn hourly_series(map: &HashMap<u32, (f64, i64)>, with_orders: bool) -> Vec<Value> {
    let first = map.keys().copied().min().map_or(8, |m| m.min(8));
    let last = map.keys().copied().max().map_or(22, |m| m.max(22));
    (first..=last)
        .map(|h| {
            let (rev, orders) = map.get(&h).copied().unwrap_or((0.0, 0));
            if with_orders {
                json!({ "hour": hour_label(h), "revenue": round2(rev), "orders": orders })
            } else {
                json!({ "hour": hour_label(h), "revenue": round2(rev) })
            }
        })
        .collect()
}

/// Insertion-ordered grouping (stand-in for Mongo `$group`, then stable sorts keep ties deterministic).
pub struct Groups<V> {
    idx: HashMap<String, usize>,
    pub items: Vec<(String, V)>,
}

impl<V: Default> Groups<V> {
    pub fn new() -> Self {
        Groups { idx: HashMap::new(), items: Vec::new() }
    }
    pub fn entry(&mut self, key: &str) -> &mut V {
        let i = match self.idx.get(key) {
            Some(i) => *i,
            None => {
                self.items.push((key.to_string(), V::default()));
                self.idx.insert(key.to_string(), self.items.len() - 1);
                self.items.len() - 1
            }
        };
        &mut self.items[i].1
    }
}

// ---------------------------------------------------------------- sales + lines
#[derive(Default)]
pub struct SaleFilter<'a> {
    pub start: &'a str,
    pub end: &'a str,
    pub payment: Option<&'a str>,
    pub invoice: Option<&'a str>,
}

impl SaleFilter<'_> {
    fn clause(&self) -> (String, Vec<String>) {
        let mut sql = "s.created_at >= ? AND s.created_at < ?".to_string();
        let mut p = vec![self.start.to_string(), self.end.to_string()];
        if let Some(m) = self.payment {
            sql.push_str(" AND s.payment_method = ?");
            p.push(m.to_string());
        }
        if let Some(i) = self.invoice {
            sql.push_str(" AND s.invoice_no LIKE ? ESCAPE '\\'");
            p.push(format!("%{}%", crate::util::escape_like(i)));
        }
        (sql, p)
    }
}

pub struct SaleRow {
    pub created_at: String,
    pub payment_method: String,
    pub total: f64,
    pub tax: f64,
    pub discount: f64,
    pub customer_id: Option<String>,
}

pub fn load_sales(conn: &Connection, f: &SaleFilter) -> rusqlite::Result<Vec<SaleRow>> {
    let (w, p) = f.clause();
    let mut stmt = conn.prepare(&format!(
        "SELECT s.created_at, s.payment_method, s.total, s.tax, s.discount, s.customer_id FROM sales s WHERE {w} ORDER BY s.created_at DESC, s._id DESC"
    ))?;
    let params: Vec<&dyn ToSql> = p.iter().map(|s| s as &dyn ToSql).collect();
    let rows = stmt.query_map(rusqlite::params_from_iter(params), |r| {
        Ok(SaleRow { created_at: r.get(0)?, payment_method: r.get(1)?, total: r.get(2)?, tax: r.get(3)?, discount: r.get(4)?, customer_id: r.get(5)? })
    })?;
    rows.collect()
}

/// One sold line with the money fields every report uses:
///  gross = price*qty; amount = after the line % discount; net = amount with the bill discount allocated
///  pro-rata (tax is never revenue); cogs = cost_price*qty; profit = net - cogs.
#[derive(Clone)]
pub struct Line {
    pub item_id: String,
    pub invoice_no: String,
    pub created_at: String,
    pub payment_method: String,
    pub sale_discount: f64,
    pub sale_tax: f64,
    pub sale_total: f64,
    pub product_id: String,
    pub product_name: Option<String>,
    pub generic_name: Option<String>,
    pub category: Option<String>,
    pub batch_number: Option<String>,
    pub qty: f64,
    pub price: f64,
    pub item_discount: f64,
    pub gross: f64,
    pub amount: f64,
    pub net: f64,
    pub cogs: f64,
    pub profit: f64,
}

/// Lines ordered like the register: newest sale first, items in insertion order.
pub fn load_lines(conn: &Connection, f: &SaleFilter) -> rusqlite::Result<Vec<Line>> {
    let mut v = Vec::new();
    each_line(conn, f, None, |l| v.push(l))?;
    Ok(v)
}

/// Number of sold lines matching the filter (the register table's total).
pub fn count_lines(conn: &Connection, f: &SaleFilter) -> rusqlite::Result<usize> {
    let (w, p) = f.clause();
    let params: Vec<&dyn ToSql> = p.iter().map(|s| s as &dyn ToSql).collect();
    let n: i64 = conn.query_row(
        &format!("SELECT count(*) FROM sales s JOIN sale_items si ON si.sale_id = s._id WHERE {w}"),
        rusqlite::params_from_iter(params),
        |r| r.get(0),
    )?;
    Ok(n as usize)
}

/// Streams the lines of `load_lines` one at a time (no Vec of the whole range), optionally one
/// `(limit, offset)` window of them, so a year of sales never has to sit in memory.
pub fn each_line(conn: &Connection, f: &SaleFilter, window: Option<(usize, usize)>, mut cb: impl FnMut(Line)) -> rusqlite::Result<()> {
    let (w, p) = f.clause();
    let lim = window.map_or(String::new(), |(l, o)| format!(" LIMIT {l} OFFSET {o}"));
    let mut stmt = conn.prepare(&format!(
        "SELECT si._id, s.invoice_no, s.created_at, s.payment_method, s.discount, s.tax, s.total, s.subtotal,
                si.product_id, p.name, p.generic_name, c.name, b.batch_number, si.qty, si.price, si.cost_price, si.discount
         FROM sales s JOIN sale_items si ON si.sale_id = s._id
         LEFT JOIN products p ON p._id = si.product_id
         LEFT JOIN categories c ON c._id = p.category_id
         LEFT JOIN batches b ON b._id = si.batch_id
         WHERE {w} ORDER BY s.created_at DESC, s._id DESC, si.rowid ASC{lim}"
    ))?;
    let params: Vec<&dyn ToSql> = p.iter().map(|s| s as &dyn ToSql).collect();
    let mut rows = stmt.query(rusqlite::params_from_iter(params))?;
    while let Some(r) = rows.next()? {
        let (qty, price, cost, idisc): (f64, f64, f64, f64) = (r.get(13)?, r.get(14)?, r.get(15)?, r.get(16)?);
        let (sale_discount, subtotal): (f64, f64) = (r.get(4)?, r.get(7)?);
        let gross = price * qty;
        let amount = gross * (1.0 - idisc / 100.0);
        let factor = if subtotal > 0.0 { (1.0 - sale_discount / subtotal).max(0.0) } else { 1.0 };
        let net = amount * factor;
        let cogs = cost * qty;
        cb(Line {
            item_id: r.get(0)?,
            invoice_no: r.get(1)?,
            created_at: r.get(2)?,
            payment_method: r.get(3)?,
            sale_discount,
            sale_tax: r.get(5)?,
            sale_total: r.get(6)?,
            product_id: r.get(8)?,
            product_name: r.get(9)?,
            generic_name: r.get(10)?,
            category: r.get(11)?,
            batch_number: r.get(12)?,
            qty,
            price,
            item_discount: idisc,
            gross,
            amount,
            net,
            cogs,
            profit: net - cogs,
        });
    }
    Ok(())
}

/// Sellable stock per product: in stock and not expired on `today`.
pub fn sellable_stock(conn: &Connection, today: &str) -> rusqlite::Result<HashMap<String, f64>> {
    let mut stmt = conn.prepare(
        "SELECT product_id, SUM(qty_available) FROM batches
         WHERE qty_available > 0 AND (expiry_date IS NULL OR expiry_date = '' OR expiry_date >= ?) GROUP BY product_id",
    )?;
    let rows = stmt.query_map([today], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?;
    rows.collect()
}

#[cfg(test)]
pub mod testutil {
    use crate::util::new_id;
    use rusqlite::Connection;

    pub fn product(conn: &Connection, name: &str, category: &str, min_stock: f64, rack: Option<&str>) -> String {
        let cat: Option<String> = conn.query_row("SELECT _id FROM categories WHERE name=?", [category], |r| r.get(0)).ok();
        let cat = cat.unwrap_or_else(|| {
            let id = new_id();
            conn.execute("INSERT INTO categories (_id,name,created_at) VALUES (?,?,'2025-01-01T00:00:00.000Z')", [&id, category]).unwrap();
            id
        });
        let man: Option<String> = conn.query_row("SELECT _id FROM manufacturers LIMIT 1", [], |r| r.get(0)).ok();
        let man = man.unwrap_or_else(|| {
            let id = new_id();
            conn.execute("INSERT INTO manufacturers (_id,name,created_at) VALUES (?,'M','2025-01-01T00:00:00.000Z')", [&id]).unwrap();
            id
        });
        let id = new_id();
        conn.execute(
            "INSERT INTO products (_id,name,category_id,manufacturer_id,unit_of_measure,minimum_stock,rack_number,created_at) VALUES (?,?,?,?, 'Strip',?,?,'2025-01-01T00:00:00.000Z')",
            rusqlite::params![id, name, cat, man, min_stock, rack],
        )
        .unwrap();
        id
    }

    pub fn batch(conn: &Connection, product: &str, no: &str, qty: f64, cost: f64, sell: f64, expiry: Option<&str>) -> String {
        let id = new_id();
        conn.execute(
            "INSERT INTO batches (_id,product_id,batch_number,qty_available,cost_price,selling_price,expiry_date,created_at) VALUES (?,?,?,?,?,?,?,'2025-01-01T00:00:00.000Z')",
            rusqlite::params![id, product, no, qty, cost, sell, expiry],
        )
        .unwrap();
        id
    }

    /// Inserts a sale with one line per `(product, batch, qty, price, cost, discount%)`.
    #[allow(clippy::too_many_arguments)]
    pub fn sale(conn: &Connection, inv: &str, at: &str, method: &str, subtotal: f64, tax: f64, discount: f64, total: f64, customer: Option<&str>, items: &[(&str, &str, f64, f64, f64, f64)]) {
        let id = new_id();
        conn.execute(
            "INSERT INTO sales (_id,invoice_no,customer_id,subtotal,tax,discount,total,payment_method,created_at) VALUES (?,?,?,?,?,?,?,?,?)",
            rusqlite::params![id, inv, customer, subtotal, tax, discount, total, method, at],
        )
        .unwrap();
        for (p, b, qty, price, cost, d) in items {
            conn.execute(
                "INSERT INTO sale_items (_id,sale_id,product_id,batch_id,qty,price,cost_price,discount,profit) VALUES (?,?,?,?,?,?,?,?,0)",
                rusqlite::params![new_id(), id, p, b, qty, price, cost, d],
            )
            .unwrap();
        }
    }
}
