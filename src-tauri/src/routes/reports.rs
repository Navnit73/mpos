//! /api/reports/{expiry,fast-moving,inventory-value,profit-loss,sales}: port of legacy/api/reports/*.
//! Aggregations run in Rust over joined rows so day/hour bucketing can use the store timezone.
use crate::api::*;
use crate::db;
use crate::util::{escape_like, round2, store_today};
use chrono::NaiveDate;
use rusqlite::{types::ToSql, Connection};
use serde_json::{json, Map, Value};
use std::cmp::Ordering;
use std::collections::HashMap;

mod common;
use common::*;

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if req.method != "GET" || segs.len() != 2 || segs[0] != "reports" {
        return None;
    }
    Some(match segs[1] {
        "expiry" => expiry(conn, req),
        "fast-moving" => fast_moving(conn, req),
        "inventory-value" => inventory_value(conn, req),
        "profit-loss" => profit_loss(conn, req),
        "sales" => sales(conn, req),
        _ => return None,
    })
}

fn f(v: &Value, k: &str) -> f64 {
    v.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0)
}

fn desc(a: f64, b: f64) -> Ordering {
    b.partial_cmp(&a).unwrap_or(Ordering::Equal)
}

fn refs(p: &[String]) -> Vec<&dyn ToSql> {
    p.iter().map(|s| s as &dyn ToSql).collect()
}

// ---------------------------------------------------------------- expiry
fn expiry(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("REPORTS", "VIEW")?;
    let search = parse_search(req, "search");
    let status = req.q("status").filter(|s| !s.is_empty()).unwrap_or("all");
    if !["all", "expired", "30days", "60days", "90days"].contains(&status) {
        return Err(ApiError::bad_request("Invalid status filter"));
    }
    let page = parse_pagination(req);
    let today = store_today(conn);
    let t = NaiveDate::parse_from_str(&today, "%Y-%m-%d").unwrap();
    let (p30, p60, p90) = (ds(shift(t, 30)), ds(shift(t, 60)), ds(shift(t, 90)));

    // `> ''` keeps only real dates: a blank expiry means "never expires" and must not count as expired.
    let (lo_op, lo, hi_op, hi) = match status {
        "expired" => (">", String::new(), "<", today.clone()),
        "30days" => (">=", today.clone(), "<=", p30.clone()),
        "60days" => (">", p30.clone(), "<=", p60.clone()),
        "90days" => (">", p60.clone(), "<=", p90.clone()),
        _ => (">", String::new(), "<=", p90.clone()),
    };
    let mut where_sql = format!("b.qty_available > 0 AND b.expiry_date {lo_op} ?1 AND b.expiry_date {hi_op} ?2");
    let mut p = vec![lo, hi];
    if !search.is_empty() {
        where_sql.push_str(" AND (pr.name LIKE ?3 ESCAPE '\\' OR b.batch_number LIKE ?3 ESCAPE '\\')");
        p.push(format!("%{}%", escape_like(&search)));
    }
    let all = db::query_all(
        conn,
        &format!(
            "SELECT b._id, COALESCE(pr.name,'Unknown') AS product_name, b.batch_number, b.qty_available, b.expiry_date, b.cost_price,
                    COALESCE(b.supplier,'-') AS supplier_name, b.qty_available * b.cost_price AS purchase_value_loss
             FROM batches b LEFT JOIN products pr ON pr._id=b.product_id WHERE {where_sql} ORDER BY b.expiry_date ASC, b._id ASC"
        ),
        &refs(&p),
    )?;
    let total = all.len();
    let mut rows = slice_page(&all, &page);
    for r in rows.iter_mut() {
        let e = r["expiry_date"].as_str().unwrap_or("").to_string();
        let label = if e < today { "Expired" } else if e <= p30 { "30 Days" } else if e <= p60 { "60 Days" } else { "90 Days" };
        r["purchase_value_loss"] = json!(round2(f(r, "purchase_value_loss")));
        r["status"] = json!(label);
    }

    let m = db::query_one(
        conn,
        "SELECT COALESCE(SUM(expiry_date < ?1),0) AS expired_count,
                COALESCE(SUM(CASE WHEN expiry_date < ?1 THEN qty_available * cost_price ELSE 0 END),0) AS expired_value,
                COALESCE(SUM(expiry_date >= ?1 AND expiry_date <= ?2),0) AS days30_count,
                COALESCE(SUM(expiry_date > ?2 AND expiry_date <= ?3),0) AS days60_count,
                COALESCE(SUM(expiry_date > ?3 AND expiry_date <= ?4),0) AS days90_count
         FROM batches WHERE qty_available > 0 AND expiry_date > '' AND expiry_date <= ?4",
        &[&today, &p30, &p60, &p90],
    )?
    .unwrap_or_else(|| json!({}));
    let mut m = m;
    m["expired_value"] = json!(round2(f(&m, "expired_value")));
    ok(json!({ "metrics": m, "table": { "data": rows, "pagination": pagination_meta(total, page.page, page.limit) } }))
}

// ---------------------------------------------------------------- inventory value
fn inventory_value(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("REPORTS", "VIEW")?;
    let search = parse_search(req, "search");
    let category: String = req.q("category").unwrap_or("").trim().chars().take(100).collect();
    let page = parse_pagination(req);
    let today = store_today(conn);

    let mut where_sql = "b.qty_available > 0".to_string();
    let mut p: Vec<String> = Vec::new();
    if !category.is_empty() {
        p.push(category);
        where_sql.push_str(&format!(" AND c.name = ?{}", p.len()));
    }
    if !search.is_empty() {
        p.push(format!("%{}%", escape_like(&search)));
        let n = p.len();
        where_sql.push_str(&format!(" AND (pr.name LIKE ?{n} ESCAPE '\\' OR b.batch_number LIKE ?{n} ESCAPE '\\')"));
    }
    p.push(today);
    let tn = p.len();
    let batches = db::query_all(
        conn,
        &format!(
            "SELECT b._id, b.product_id, pr.name AS pname, pr.rack_number AS rack, c.name AS cname, b.batch_number, b.qty_available,
                    b.cost_price, b.selling_price, b.expiry_date,
                    (b.expiry_date IS NOT NULL AND b.expiry_date <> '' AND b.expiry_date < ?{tn}) AS is_expired,
                    b.qty_available * b.cost_price AS total_cost_value, b.qty_available * b.selling_price AS expected_revenue
             FROM batches b LEFT JOIN products pr ON pr._id=b.product_id LEFT JOIN categories c ON c._id=pr.category_id
             WHERE {where_sql} ORDER BY total_cost_value DESC, b._id ASC"
        ),
        &refs(&p),
    )?;

    let section = req.q("section");
    let want_summary = !page.export && section != Some("table");
    let want_table = page.export || section != Some("summary");
    let mut out = Map::new();

    if want_summary {
        let mut products: std::collections::HashSet<&str> = Default::default();
        let (mut qty, mut purchase, mut selling, mut sellable_cost, mut expired) = (0.0, 0.0, 0.0, 0.0, 0.0);
        #[derive(Default)]
        struct P { cost: f64, sell: f64, qty: f64, name: Option<String>, rack: Option<String>, cat: Option<String> }
        let mut by_product: Groups<P> = Groups::new();
        for b in &batches {
            let exp = b["is_expired"].as_i64() == Some(1);
            let (cost_v, rev) = (f(b, "total_cost_value"), f(b, "expected_revenue"));
            products.insert(b["product_id"].as_str().unwrap_or(""));
            qty += f(b, "qty_available");
            purchase += cost_v;
            if exp { expired += cost_v } else { selling += rev; sellable_cost += cost_v }
            let g = by_product.entry(b["product_id"].as_str().unwrap_or(""));
            g.cost += cost_v;
            g.qty += f(b, "qty_available");
            if !exp { g.sell += rev }
            g.name = b["pname"].as_str().map(String::from);
            g.rack = b["rack"].as_str().map(String::from);
            g.cat = b["cname"].as_str().map(String::from);
        }
        out.insert("metrics".into(), json!({
            "total_products": products.len(), "total_stock_qty": num(qty), "purchase_value": round2(purchase),
            "selling_value": round2(selling), "expired_value": round2(expired), "expected_profit": round2(selling - sellable_cost),
        }));
        let mut cats: Groups<(f64, f64)> = Groups::new();
        let mut racks: Groups<(f64, f64)> = Groups::new();
        for (_, g) in &by_product.items {
            let c = cats.entry(g.cat.as_deref().filter(|s| !s.is_empty()).unwrap_or("General Health"));
            c.0 += g.cost;
            c.1 += g.sell;
            let r = racks.entry(g.rack.as_deref().filter(|s| !s.is_empty()).unwrap_or("Unassigned"));
            r.0 += g.qty;
            r.1 += g.cost;
        }
        let mut cat_rows = cats.items;
        cat_rows.sort_by(|a, b| desc(a.1 .0, b.1 .0));
        let mut top: Vec<&(String, P)> = by_product.items.iter().collect();
        top.sort_by(|a, b| desc(a.1.cost, b.1.cost));
        let mut rack_rows = racks.items;
        rack_rows.sort_by(|a, b| desc(a.1 .0, b.1 .0));
        out.insert("charts".into(), json!({
            "categoryValue": cat_rows.iter().map(|(n, v)| json!({"name": n, "cost_value": round2(v.0), "selling_value": round2(v.1)})).collect::<Vec<_>>(),
            "topValuedProducts": top.iter().take(5).map(|(_, g)| json!({"name": g.name.clone().unwrap_or("Unknown Product".into()), "value": round2(g.cost), "qty": num(g.qty)})).collect::<Vec<_>>(),
            "rackDistribution": rack_rows.iter().take(6).map(|(r, v)| json!({"rack": r, "qty": num(v.0), "value": round2(v.1)})).collect::<Vec<_>>(),
        }));
    }
    if want_table {
        let total = if page.export { batches.len().min(MAX_EXPORT_ROWS) } else { batches.len() };
        let data: Vec<Value> = slice_page(&batches, &page)
            .iter()
            .map(|b| {
                json!({
                    "_id": b["_id"], "product_name": b["pname"].as_str().unwrap_or("Unknown"), "category": b["cname"].as_str().unwrap_or("-"),
                    "rack_location": b["rack"].as_str().unwrap_or("-"), "batch_number": b["batch_number"], "qty_available": b["qty_available"],
                    "cost_price": b["cost_price"], "selling_price": b["selling_price"], "expiry_date": b["expiry_date"],
                    "is_expired": b["is_expired"].as_i64() == Some(1),
                    "total_cost_value": round2(f(b, "total_cost_value")), "expected_revenue": round2(f(b, "expected_revenue")),
                })
            })
            .collect();
        out.insert("table".into(), json!({ "data": data, "pagination": pagination_meta(total, page.page, page.limit) }));
    }
    ok(Value::Object(out))
}

// ---------------------------------------------------------------- shared line loading
fn range_for(conn: &Connection, req: &Req) -> Result<(chrono_tz::Tz, Range), ApiError> {
    let tz = store_tz(conn);
    let range = resolve_range(req, tz, "30days", 366, today_in(tz))?;
    Ok((tz, range))
}

// ---------------------------------------------------------------- fast moving
fn fast_moving(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("REPORTS", "VIEW")?;
    let search = parse_search(req, "search").to_lowercase();
    let page = parse_pagination(req);
    let (tz, range) = range_for(conn, req)?;
    let today = today_in(tz);
    let last_day = range.to.min(today);
    let days_in_period = ((last_day - range.from).num_days() + 1).max(1) as f64;

    let mut lines = load_lines(conn, &SaleFilter { start: &range.start, end: &range.end, ..Default::default() })?;
    if !search.is_empty() {
        lines.retain(|l| contains_ci(&l.product_name, &search));
    }
    let stock = sellable_stock(conn, &ds(today))?;

    #[derive(Default)]
    struct G { name: Option<String>, cat: Option<String>, qty: f64, rev: f64, profit: f64 }
    let mut groups: Groups<G> = Groups::new();
    for l in &lines {
        let g = groups.entry(&l.product_id);
        if g.name.is_none() { g.name = l.product_name.clone() }
        if g.cat.is_none() { g.cat = l.category.clone() }
        g.qty += l.qty;
        g.rev += l.net;
        g.profit += l.profit;
    }
    struct Row { id: String, name: String, cat: String, qty: f64, rev: f64, profit: f64, stock: f64, avg: f64, days: f64 }
    let mut rows: Vec<Row> = groups
        .items
        .into_iter()
        .map(|(id, g)| {
            let st = stock.get(&id).copied().unwrap_or(0.0);
            let avg = g.qty / days_in_period;
            let days = if avg > 0.0 { st / avg } else { 9999.0 };
            Row { name: g.name.unwrap_or("Unknown Product".into()), cat: g.cat.unwrap_or("General Health".into()), qty: g.qty, rev: g.rev, profit: g.profit, stock: st, avg, days, id }
        })
        .collect();
    rows.sort_by(|a, b| desc(a.qty, b.qty).then_with(|| a.id.cmp(&b.id)));

    let top_units: Vec<Value> = rows.iter().take(10).map(|r| json!({"name": r.name, "qty_sold": num(r.qty), "revenue": round2(r.rev)})).collect();
    let mut cats: Groups<(f64, f64)> = Groups::new();
    for r in &rows {
        let c = cats.entry(&r.cat);
        c.0 += r.qty;
        c.1 += r.rev;
    }
    let mut cat_rows = cats.items;
    cat_rows.sort_by(|a, b| desc(a.1 .0, b.1 .0));
    let mut at_risk: Vec<&Row> = rows.iter().filter(|r| r.days < 14.0).collect();
    let at_risk_count = at_risk.len();
    at_risk.sort_by(|a, b| a.days.partial_cmp(&b.days).unwrap_or(Ordering::Equal).then_with(|| desc(a.qty, b.qty)));

    let total = rows.len();
    let table: Vec<Value> = slice_page(&rows.iter().collect::<Vec<_>>(), &page)
        .iter()
        .map(|r| {
            json!({
                "_id": r.id, "product_name": r.name, "category": r.cat, "qty_sold": num(r.qty), "revenue_generated": round2(r.rev),
                "profit_generated": round2(r.profit), "current_stock": num(r.stock), "avg_daily_sales": round2(r.avg),
                "estimated_stock_days": if r.days == 9999.0 { json!(9999) } else { json!(round2(r.days)) },
            })
        })
        .collect();
    ok(json!({
        "metrics": { "topPerformers": top_units.iter().take(3).map(|p| p["name"].clone()).collect::<Vec<_>>(), "totalAnalyzed": total, "atRiskCount": at_risk_count },
        "charts": {
            "topUnits": top_units,
            "categoryVelocity": cat_rows.iter().map(|(n, v)| json!({"name": n, "qty": num(v.0), "revenue": round2(v.1)})).collect::<Vec<_>>(),
            "atRiskStockouts": at_risk.iter().take(5).map(|r| json!({"name": r.name, "qty_sold": num(r.qty), "current_stock": num(r.stock), "days_left": round2(r.days)})).collect::<Vec<_>>(),
        },
        "table": { "data": table, "pagination": pagination_meta(total, page.page, page.limit) },
    }))
}

// ---------------------------------------------------------------- profit & loss
fn profit_loss(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("REPORTS", "VIEW")?;
    let search = parse_search(req, "search").to_lowercase();
    let page = parse_pagination(req);
    let (tz, range) = range_for(conn, req)?;
    let mut lines = load_lines(conn, &SaleFilter { start: &range.start, end: &range.end, ..Default::default() })?;
    if !search.is_empty() {
        lines.retain(|l| contains_ci(&l.product_name, &search) || contains_ci(&l.generic_name, &search));
    }

    let (mut gross, mut after_item, mut net, mut cost) = (0.0, 0.0, 0.0, 0.0);
    let mut daily: HashMap<String, (f64, f64, f64)> = HashMap::new();
    let mut cats: Groups<(f64, f64)> = Groups::new();
    #[derive(Default)]
    struct G { name: Option<String>, cat: Option<String>, qty: f64, rev: f64, cost: f64 }
    let mut prods: Groups<G> = Groups::new();
    for l in &lines {
        gross += l.gross;
        after_item += l.amount;
        net += l.net;
        cost += l.cogs;
        if let Some(t) = local(&l.created_at, tz) {
            let d = daily.entry(ds(t.date_naive())).or_default();
            d.0 += l.net;
            d.1 += l.cogs;
            d.2 += l.profit;
        }
        let c = cats.entry(l.category.as_deref().unwrap_or("General Health"));
        c.0 += l.profit;
        c.1 += l.net;
        let g = prods.entry(&l.product_id);
        if g.name.is_none() { g.name = l.product_name.clone() }
        if g.cat.is_none() { g.cat = l.category.clone() }
        g.qty += l.qty;
        g.rev += l.net;
        g.cost += l.cogs;
    }
    let item_disc = round2(gross - after_item);
    let bill_disc = round2(after_item - net);
    let gross_profit = round2(net - cost);
    let metrics = json!({
        "gross_sales": round2(gross), "gross_revenue": round2(net), "product_cost": round2(cost),
        "discounts_given": round2(item_disc + bill_disc), "gross_profit": gross_profit, "margin_pct": margin_pct(gross_profit, net),
    });

    let trend: Vec<Value> = each_day(range.from, range.to)
        .into_iter()
        .map(|d| {
            let v = daily.get(&ds(d)).copied().unwrap_or_default();
            json!({"date": ds(d), "revenue": round2(v.0), "cogs": round2(v.1), "profit": round2(v.2)})
        })
        .collect();
    let mut cat_rows = cats.items;
    cat_rows.sort_by(|a, b| desc(a.1 .0, b.1 .0));
    struct Row { id: String, name: Option<String>, cat: Option<String>, qty: f64, rev: f64, cost: f64, profit: f64 }
    let mut rows: Vec<Row> = prods.items.into_iter().map(|(id, g)| Row { id, name: g.name, cat: g.cat, qty: g.qty, rev: g.rev, cost: g.cost, profit: g.rev - g.cost }).collect();
    rows.sort_by(|a, b| desc(a.profit, b.profit).then_with(|| a.id.cmp(&b.id)));
    let total = rows.len();
    let table: Vec<Value> = slice_page(&rows.iter().collect::<Vec<_>>(), &page)
        .iter()
        .map(|r| {
            let margin = if r.rev > 0.0 { (r.rev - r.cost) / r.rev * 100.0 } else { 0.0 };
            json!({
                "_id": r.id, "product_name": r.name.clone().unwrap_or("Unknown Product".into()), "category": r.cat.clone().unwrap_or("-".into()),
                "qty_sold": num(r.qty), "total_revenue": round2(r.rev), "total_cost": round2(r.cost), "profit": round2(r.profit), "margin_pct": round2(margin),
            })
        })
        .collect();
    ok(json!({
        "metrics": metrics,
        "charts": {
            "dailyProfitTrend": trend,
            "categoryProfit": cat_rows.iter().map(|(n, v)| json!({"name": n, "profit": round2(v.0), "revenue": round2(v.1)})).collect::<Vec<_>>(),
            "topProfitableProducts": rows.iter().take(5).map(|r| json!({"name": r.name.clone().unwrap_or("Unknown Medicine".into()), "profit": round2(r.profit), "revenue": round2(r.rev)})).collect::<Vec<_>>(),
            "waterfall": [
                {"category": "Gross Sales", "amount": metrics["gross_sales"], "fill": "#f59e0b"},
                {"category": "Discounts", "amount": metrics["discounts_given"], "fill": "#f97316"},
                {"category": "COGS (Stock Cost)", "amount": metrics["product_cost"], "fill": "#ef4444"},
                {"category": "Net Profit", "amount": metrics["gross_profit"], "fill": "#10b981"},
            ],
            "discountBreakdown": [{"name": "Item Discounts", "amount": item_disc}, {"name": "Global Invoice Discounts", "amount": bill_disc}],
        },
        "table": { "data": table, "pagination": pagination_meta(total, page.page, page.limit) },
    }))
}

// ---------------------------------------------------------------- sales
fn sales(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("REPORTS", "VIEW")?;
    let search = parse_search(req, "search");
    let method = req.q("paymentMethod").unwrap_or("").to_uppercase();
    if !method.is_empty() && !["CASH", "CARD", "UPI", "OTHER"].contains(&method.as_str()) {
        return Err(ApiError::bad_request("Invalid payment method"));
    }
    let page = parse_pagination(req);
    let (tz, range) = range_for(conn, req)?;
    let filter = SaleFilter {
        start: &range.start,
        end: &range.end,
        payment: (!method.is_empty()).then_some(method.as_str()),
        invoice: (!search.is_empty()).then_some(search.as_str()),
    };
    let lines = load_lines(conn, &filter)?;

    let section = req.q("section");
    let want_summary = !page.export && section != Some("table");
    let want_table = page.export || section != Some("summary");
    let table_json = |total: usize| -> Value {
        let data: Vec<Value> = slice_page(&lines, &page)
            .iter()
            .map(|l| {
                json!({
                    "_id": l.item_id, "invoice_no": l.invoice_no, "created_at": l.created_at, "payment_method": l.payment_method,
                    "product_name": l.product_name.clone().unwrap_or("Unknown Product".into()),
                    "batch_number": l.batch_number.clone().unwrap_or("N/A".into()), "qty": num(l.qty), "price": l.price,
                    "item_discount": l.item_discount, "sale_discount": l.sale_discount, "sale_tax": l.sale_tax, "sale_total": l.sale_total,
                    "profit": round2(l.profit),
                })
            })
            .collect();
        json!({ "data": data, "pagination": pagination_meta(total, page.page, page.limit) })
    };

    if !want_summary {
        let total = if page.export { lines.len().min(MAX_EXPORT_ROWS) } else { lines.len() };
        return ok(json!({ "table": table_json(total) }));
    }

    let sales = load_sales(conn, &filter)?;
    let (mut rev, mut tax, mut disc) = (0.0, 0.0, 0.0);
    let mut payments: Groups<(f64, i64)> = Groups::new();
    let mut hourly: HashMap<u32, (f64, i64)> = HashMap::new();
    let mut customers: Groups<(f64, i64)> = Groups::new();
    #[derive(Default, Clone)]
    struct Day { revenue: f64, orders: i64, cash: f64, card: f64, upi: f64, other: f64, profit: f64 }
    let mut days: HashMap<String, Day> = each_day(range.from, range.to).into_iter().map(|d| (ds(d), Day::default())).collect();
    for s in &sales {
        rev += s.total;
        tax += s.tax;
        disc += s.discount;
        let p = payments.entry(&s.payment_method);
        p.0 += s.total;
        p.1 += 1;
        let c = customers.entry(if s.customer_id.as_deref().map_or(false, |c| !c.is_empty()) { "Registered Patient" } else { "Walk-in Customer" });
        c.0 += s.total;
        c.1 += 1;
        if let Some(t) = local(&s.created_at, tz) {
            use chrono::Timelike;
            let h = hourly.entry(t.hour()).or_default();
            h.0 += s.total;
            h.1 += 1;
            if let Some(d) = days.get_mut(&ds(t.date_naive())) {
                d.revenue += s.total;
                d.orders += 1;
                match s.payment_method.to_uppercase().as_str() {
                    "CASH" => d.cash += s.total,
                    "CARD" => d.card += s.total,
                    "UPI" => d.upi += s.total,
                    _ => d.other += s.total,
                }
            }
        }
    }
    let mut total_qty = 0.0;
    let mut tops: Groups<(f64, f64)> = Groups::new();
    let mut cats: Groups<(f64, f64)> = Groups::new();
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    for l in &lines {
        total_qty += l.qty;
        let t = tops.entry(&l.product_id);
        t.0 += l.qty;
        t.1 += l.net;
        names.entry(l.product_id.clone()).or_insert_with(|| l.product_name.clone());
        let c = cats.entry(l.category.as_deref().unwrap_or("General Health"));
        c.0 += l.net;
        c.1 += l.qty;
        if let Some(t) = local(&l.created_at, tz) {
            if let Some(d) = days.get_mut(&ds(t.date_naive())) {
                d.profit += l.profit;
            }
        }
    }
    let (mut max_rev, mut best_day) = (0.0, "N/A".to_string());
    let daily_trend: Vec<Value> = each_day(range.from, range.to)
        .into_iter()
        .map(|d| {
            let e = &days[&ds(d)];
            if e.revenue > max_rev {
                max_rev = e.revenue;
                best_day = ds(d);
            }
            json!({"date": ds(d), "revenue": round2(e.revenue), "orders": e.orders, "cash": round2(e.cash), "card": round2(e.card),
                   "upi": round2(e.upi), "other": round2(e.other), "profit": round2(e.profit)})
        })
        .collect();
    payments.items.sort_by(|a, b| desc(a.1 .0, b.1 .0));
    let mut top_rows = tops.items;
    top_rows.sort_by(|a, b| desc(a.1 .1, b.1 .1));
    let mut cat_rows = cats.items;
    cat_rows.sort_by(|a, b| desc(a.1 .0, b.1 .0));
    let orders = sales.len();

    let mut out = json!({
        "metrics": {
            "totalRevenue": round2(rev), "totalTax": round2(tax), "totalDiscount": round2(disc), "totalOrders": orders,
            "avgOrderValue": round2(if orders > 0 { rev / orders as f64 } else { 0.0 }), "totalQtySold": num(total_qty),
            "bestDay": best_day, "bestDayRevenue": round2(max_rev),
        },
        "charts": {
            "dailyTrend": daily_trend,
            "paymentMethods": payments.items.iter().map(|(m, v)| json!({"method": m, "revenue": round2(v.0), "count": v.1})).collect::<Vec<_>>(),
            "hourlyTrend": hourly_series(&hourly, true),
            "customerType": customers.items.iter().map(|(n, v)| json!({"name": n, "revenue": round2(v.0), "count": v.1})).collect::<Vec<_>>(),
            "topProducts": top_rows.iter().take(5).map(|(id, v)| json!({"name": names.get(id).cloned().flatten().unwrap_or("Unknown Medicine".into()), "revenue": round2(v.1), "qty": num(v.0)})).collect::<Vec<_>>(),
            "categoryBreakdown": cat_rows.iter().map(|(n, v)| json!({"name": n, "revenue": round2(v.0), "qty": num(v.1)})).collect::<Vec<_>>(),
        },
    });
    if want_table {
        out["table"] = table_json(lines.len());
    }
    ok(out)
}

#[cfg(test)]
mod tests {
    use super::testutil_reexport::*;
    use super::*;
    use crate::auth;

    fn get(conn: &mut Connection, path: &str, q: &[(&str, &str)]) -> Value {
        let mut req = Req::new("GET", path, json!(null)).with_session(auth::test_session(conn));
        for (k, v) in q {
            req = req.with_query(k, v);
        }
        match handle(conn, &req).unwrap().unwrap() {
            Resp::Json { body, .. } => body,
            _ => panic!("binary"),
        }
    }

    const RANGE: [(&str, &str); 3] = [("dateRange", "custom"), ("startDate", "2025-03-10"), ("endDate", "2025-03-12")];

    /// Two sales: #1 on 03-10 (A: 2 x 100, 10% line discount, 18 bill discount), #2 on 03-12 (B: 4 x 50).
    fn seed(conn: &Connection) -> (String, String) {
        let a = product(conn, "Aspirin", "Tablets", 5.0, Some("R1"));
        let b = product(conn, "Brufen", "Syrups", 0.0, None);
        let ba = batch(conn, &a, "A1", 10.0, 60.0, 100.0, Some("2030-01-01"));
        let bb = batch(conn, &b, "B1", 20.0, 20.0, 50.0, None);
        sale(conn, "INV-1", "2025-03-10T10:00:00.000Z", "CASH", 180.0, 8.1, 18.0, 170.1, None, &[(&a, &ba, 2.0, 100.0, 60.0, 10.0)]);
        sale(conn, "INV-2", "2025-03-12T14:30:00.000Z", "UPI", 200.0, 10.0, 0.0, 210.0, None, &[(&b, &bb, 4.0, 50.0, 20.0, 0.0)]);
        (a, b)
    }

    #[test]
    fn sales_report_totals() {
        let mut conn = crate::db::test_conn();
        seed(&conn);
        let r = get(&mut conn, "/api/reports/sales", &RANGE);
        let m = &r["metrics"];
        assert_eq!(m["totalRevenue"], json!(380.1));
        assert_eq!(m["totalTax"], json!(18.1));
        assert_eq!(m["totalDiscount"], json!(18.0));
        assert_eq!(m["totalOrders"], json!(2));
        assert_eq!(m["totalQtySold"], json!(6));
        assert_eq!(m["bestDay"], json!("2025-03-12"));
        let trend = r["charts"]["dailyTrend"].as_array().unwrap();
        assert_eq!(trend.len(), 3);
        assert_eq!(trend[0]["cash"], json!(170.1));
        assert_eq!(trend[0]["profit"], json!(42.0));
        assert_eq!(trend[1]["revenue"], json!(0.0));
        assert_eq!(trend[2]["upi"], json!(210.0));
        assert_eq!(r["charts"]["topProducts"][0]["name"], json!("Brufen"));
        assert_eq!(r["charts"]["hourlyTrend"].as_array().unwrap().len(), 15);
        assert_eq!(r["table"]["pagination"]["total"], json!(2));
        assert_eq!(r["table"]["data"][0]["invoice_no"], json!("INV-2"));
        // filters
        let r = get(&mut conn, "/api/reports/sales", &[RANGE[0], RANGE[1], RANGE[2], ("paymentMethod", "cash")]);
        assert_eq!(r["metrics"]["totalOrders"], json!(1));
        let r = get(&mut conn, "/api/reports/sales", &[RANGE[0], RANGE[1], RANGE[2], ("section", "table")]);
        assert!(r.get("metrics").is_none());
    }

    #[test]
    fn store_timezone_buckets_days() {
        let mut conn = crate::db::test_conn();
        seed(&conn);
        auth::test_session(&conn);
        conn.execute("UPDATE store SET timezone='Asia/Kolkata'", []).unwrap();
        // 10:00Z is 15:30 IST (same day); a 19:00Z sale is 00:30 IST the next day.
        let p = product(&conn, "Late", "Tablets", 0.0, None);
        let b = batch(&conn, &p, "L1", 5.0, 1.0, 2.0, None);
        sale(&conn, "INV-3", "2025-03-10T19:00:00.000Z", "CARD", 2.0, 0.0, 0.0, 2.0, None, &[(&p, &b, 1.0, 2.0, 1.0, 0.0)]);
        let r = get(&mut conn, "/api/reports/sales", &RANGE);
        let trend = r["charts"]["dailyTrend"].as_array().unwrap();
        assert_eq!(trend[1]["card"], json!(2.0));
        assert_eq!(trend[0]["card"], json!(0.0));
    }

    #[test]
    fn invalid_params_and_permissions() {
        let mut conn = crate::db::test_conn();
        let r = Req::new("GET", "/api/reports/sales", json!(null)).with_query("paymentMethod", "x").with_session(auth::test_session(&conn));
        assert_eq!(handle(&mut conn, &r).unwrap().unwrap_err().message, "Invalid payment method");
        let r = Req::new("GET", "/api/reports/sales", json!(null)).with_query("dateRange", "custom").with_session(auth::test_session(&conn));
        assert_eq!(handle(&mut conn, &r).unwrap().unwrap_err().status, 400);
        let r = Req::new("GET", "/api/reports/expiry", json!(null)).with_query("status", "bogus").with_session(auth::test_session(&conn));
        assert_eq!(handle(&mut conn, &r).unwrap().unwrap_err().message, "Invalid status filter");
        let r = Req::new("GET", "/api/reports/sales", json!(null));
        assert_eq!(handle(&mut conn, &r).unwrap().unwrap_err().status, 401);
        assert!(handle(&mut conn, &Req::new("GET", "/api/reports/nope", json!(null))).is_none());
    }

    #[test]
    fn profit_loss_numbers() {
        let mut conn = crate::db::test_conn();
        seed(&conn);
        let r = get(&mut conn, "/api/reports/profit-loss", &RANGE);
        let m = &r["metrics"];
        assert_eq!(m["gross_sales"], json!(400.0)); // 200 + 200
        assert_eq!(m["gross_revenue"], json!(362.0)); // 162 + 200
        assert_eq!(m["product_cost"], json!(200.0));
        assert_eq!(m["discounts_given"], json!(38.0)); // 20 item + 18 bill
        assert_eq!(m["gross_profit"], json!(162.0));
        assert_eq!(m["margin_pct"], json!(44.75));
        assert_eq!(r["table"]["data"][0]["product_name"], json!("Brufen")); // profit 120 > 42
        assert_eq!(r["table"]["data"][1]["profit"], json!(42.0));
        assert_eq!(r["charts"]["discountBreakdown"][1]["amount"], json!(18.0));
        assert_eq!(r["charts"]["categoryProfit"][0]["name"], json!("Syrups"));
        let r = get(&mut conn, "/api/reports/profit-loss", &[RANGE[0], RANGE[1], RANGE[2], ("search", "aspi")]);
        assert_eq!(r["table"]["pagination"]["total"], json!(1));
        assert_eq!(r["metrics"]["gross_profit"], json!(42.0));
    }

    #[test]
    fn inventory_value_numbers() {
        let mut conn = crate::db::test_conn();
        let a = product(&conn, "Aspirin", "Tablets", 0.0, Some("R1"));
        let b = product(&conn, "Brufen", "Syrups", 0.0, None);
        batch(&conn, &a, "A1", 10.0, 6.0, 10.0, Some("2099-01-01"));
        batch(&conn, &a, "A2", 5.0, 6.0, 10.0, Some("2000-01-01")); // expired
        batch(&conn, &b, "B1", 4.0, 2.0, 5.0, None);
        batch(&conn, &b, "B0", 0.0, 2.0, 5.0, None); // no stock: ignored
        let r = get(&mut conn, "/api/reports/inventory-value", &[]);
        let m = &r["metrics"];
        assert_eq!(m["total_products"], json!(2));
        assert_eq!(m["total_stock_qty"], json!(19));
        assert_eq!(m["purchase_value"], json!(98.0)); // 60+30+8
        assert_eq!(m["selling_value"], json!(120.0)); // 100+20 (expired excluded)
        assert_eq!(m["expired_value"], json!(30.0));
        assert_eq!(m["expected_profit"], json!(52.0)); // 120 - (60+8)
        assert_eq!(r["charts"]["topValuedProducts"][0]["name"], json!("Aspirin"));
        assert_eq!(r["charts"]["rackDistribution"][0]["rack"], json!("R1"));
        assert_eq!(r["table"]["pagination"]["total"], json!(3));
        assert_eq!(r["table"]["data"][0]["total_cost_value"], json!(60.0));
        let r = get(&mut conn, "/api/reports/inventory-value", &[("category", "Syrups"), ("section", "summary")]);
        assert_eq!(r["metrics"]["purchase_value"], json!(8.0));
        assert!(r.get("table").is_none());
    }

    #[test]
    fn expiry_buckets() {
        let mut conn = crate::db::test_conn();
        let today = NaiveDate::parse_from_str(&store_today(&conn), "%Y-%m-%d").unwrap();
        let at = |n: i64| ds(shift(today, n));
        let a = product(&conn, "Aspirin", "Tablets", 0.0, None);
        batch(&conn, &a, "E", 2.0, 3.0, 5.0, Some(&at(-1)));
        batch(&conn, &a, "D30", 1.0, 3.0, 5.0, Some(&at(30)));
        batch(&conn, &a, "D31", 1.0, 3.0, 5.0, Some(&at(31)));
        batch(&conn, &a, "D90", 1.0, 3.0, 5.0, Some(&at(90)));
        batch(&conn, &a, "D91", 1.0, 3.0, 5.0, Some(&at(91)));
        batch(&conn, &a, "NONE", 1.0, 3.0, 5.0, None);
        batch(&conn, &a, "EMPTY", 1.0, 3.0, 5.0, Some(""));
        let r = get(&mut conn, "/api/reports/expiry", &[]);
        let m = &r["metrics"];
        assert_eq!((m["expired_count"].as_i64(), m["days30_count"].as_i64(), m["days60_count"].as_i64(), m["days90_count"].as_i64()), (Some(1), Some(1), Some(1), Some(1)));
        assert_eq!(m["expired_value"], json!(6.0));
        assert_eq!(r["table"]["pagination"]["total"], json!(4));
        assert_eq!(r["table"]["data"][0]["status"], json!("Expired"));
        assert_eq!(r["table"]["data"][0]["purchase_value_loss"], json!(6.0));
        assert_eq!(r["table"]["data"][3]["status"], json!("90 Days"));
        let r = get(&mut conn, "/api/reports/expiry", &[("status", "60days")]);
        assert_eq!(r["table"]["data"].as_array().unwrap().len(), 1);
        assert_eq!(r["table"]["data"][0]["batch_number"], json!("D31"));
        let r = get(&mut conn, "/api/reports/expiry", &[("status", "expired"), ("search", "asp")]);
        assert_eq!(r["table"]["data"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn fast_moving_ranking() {
        let mut conn = crate::db::test_conn();
        let (a, _b) = seed(&conn);
        // Range is in the past, so the average spans all 3 days: A sold 2 (0.67/day), B sold 4 (1.33/day).
        let r = get(&mut conn, "/api/reports/fast-moving", &RANGE);
        let t = r["table"]["data"].as_array().unwrap();
        assert_eq!(t[0]["product_name"], json!("Brufen"));
        assert_eq!(t[0]["qty_sold"], json!(4));
        assert_eq!(t[0]["avg_daily_sales"], json!(1.33));
        assert_eq!(t[0]["current_stock"], json!(20));
        assert_eq!(t[0]["estimated_stock_days"], json!(15.0));
        assert_eq!(t[1]["_id"], json!(a));
        assert_eq!(t[1]["estimated_stock_days"], json!(15.0));
        assert_eq!(r["metrics"]["totalAnalyzed"], json!(2));
        assert_eq!(r["metrics"]["atRiskCount"], json!(0));
        assert_eq!(r["charts"]["topUnits"][0]["revenue"], json!(200.0));
        assert_eq!(r["charts"]["categoryVelocity"][0]["name"], json!("Syrups"));
    }

    #[test]
    fn pagination_slices() {
        let mut conn = crate::db::test_conn();
        seed(&conn);
        let r = get(&mut conn, "/api/reports/sales", &[RANGE[0], RANGE[1], RANGE[2], ("section", "table"), ("limit", "1"), ("page", "2")]);
        assert_eq!(r["table"]["data"][0]["invoice_no"], json!("INV-1"));
        assert_eq!(r["table"]["pagination"]["totalPages"], json!(2));
    }
}

#[cfg(test)]
mod testutil_reexport {
    pub use super::common::testutil::*;
}
