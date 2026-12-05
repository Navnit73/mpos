//! /api/dashboard: port of legacy/api/dashboard/route.ts (KPIs + charts, store-timezone days).
use crate::api::*;
use crate::util::round2;
use chrono::Timelike;
use rusqlite::Connection;
use serde_json::json;
use std::cmp::Ordering;
use std::collections::HashMap;

#[path = "reports/common.rs"]
mod common;
use common::*;

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    if req.method != "GET" || req.segs() != ["dashboard"] {
        return None;
    }
    Some(dashboard(conn, req))
}

fn desc(a: f64, b: f64) -> Ordering {
    b.partial_cmp(&a).unwrap_or(Ordering::Equal)
}

fn dashboard(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("REPORTS", "VIEW")?;
    let tz = store_tz(conn);
    let today = today_in(tz);
    let range = resolve_range(req, tz, "today", 367, today)?;
    let today_s = ds(today);

    let lines = load_lines(conn, &SaleFilter { start: &range.start, end: &range.end, ..Default::default() })?;
    let sales = load_sales(conn, &SaleFilter { start: &range.start, end: &range.end, ..Default::default() })?;

    let mut trend: HashMap<String, (f64, f64)> = HashMap::new();
    let mut payments: Groups<(f64, i64)> = Groups::new();
    let mut hourly: HashMap<u32, (f64, i64)> = HashMap::new();
    for s in &sales {
        let p = payments.entry(&s.payment_method);
        p.0 += s.total;
        p.1 += 1;
        if let Some(t) = local(&s.created_at, tz) {
            trend.entry(ds(t.date_naive())).or_default().0 += s.total;
            hourly.entry(t.hour()).or_default().0 += s.total;
        }
    }
    let mut prods: Groups<(f64, f64)> = Groups::new();
    let mut cats: Groups<f64> = Groups::new();
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    for l in &lines {
        if let Some(t) = local(&l.created_at, tz) {
            trend.entry(ds(t.date_naive())).or_default().1 += l.profit;
        }
        let p = prods.entry(&l.product_id);
        p.0 += l.qty;
        p.1 += l.net;
        names.entry(l.product_id.clone()).or_insert_with(|| l.product_name.clone());
        *cats.entry(l.category.as_deref().unwrap_or("General Health")) += l.net;
    }
    let chart_data: Vec<_> = each_day(range.from, range.to)
        .into_iter()
        .map(|d| {
            let v = trend.get(&ds(d)).copied().unwrap_or_default();
            json!({"date": ds(d), "revenue": round2(v.0), "profit": round2(v.1)})
        })
        .collect();
    payments.items.sort_by(|a, b| desc(a.1 .0, b.1 .0));
    let mut top = prods.items;
    top.sort_by(|a, b| desc(a.1 .0, b.1 .0));
    let mut cat_rows = cats.items;
    cat_rows.sort_by(|a, b| desc(a.1, b.1));

    // Today and this month, independent of the selected range.
    let (t0, t1) = (local_midnight_iso(today, tz), local_midnight_iso(shift(today, 1), tz));
    let today_sales: f64 = conn.query_row("SELECT COALESCE(SUM(total),0) FROM sales WHERE created_at >= ?1 AND created_at < ?2", [&t0, &t1], |r| r.get(0))?;
    let (m0, m1) = (local_midnight_iso(month_start(today), tz), local_midnight_iso(shift(month_end(today), 1), tz));
    let month_lines = load_lines(conn, &SaleFilter { start: &m0, end: &m1, ..Default::default() })?;
    let monthly_profit: f64 = month_lines.iter().map(|l| l.profit).sum();

    let plus30 = ds(shift(today, 30));
    let expiring: i64 = conn.query_row(
        "SELECT count(*) FROM batches WHERE qty_available > 0 AND expiry_date >= ?1 AND expiry_date <= ?2",
        [&today_s, &plus30],
        |r| r.get(0),
    )?;
    let inventory_value: f64 = conn.query_row("SELECT COALESCE(SUM(cost_price * qty_available),0) FROM batches WHERE qty_available > 0", [], |r| r.get(0))?;
    let stock = sellable_stock(conn, &today_s)?;
    let mut stmt = conn.prepare("SELECT _id, minimum_stock FROM products WHERE status = 'ACTIVE'")?;
    let low_stock = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))?
        .filter_map(|r| r.ok())
        .filter(|(id, min)| stock.get(id).copied().unwrap_or(0.0) <= *min)
        .count();

    ok(json!({
        "metrics": {
            "todaySales": round2(today_sales), "monthlyProfit": round2(monthly_profit), "lowStockCount": low_stock,
            "expiringSoonCount": expiring, "inventoryValue": round2(inventory_value),
        },
        "chartData": chart_data,
        "paymentMethods": payments.items.iter().map(|(m, v)| json!({"method": m, "revenue": round2(v.0), "count": v.1})).collect::<Vec<_>>(),
        "categoryBreakdown": cat_rows.iter().map(|(n, v)| json!({"name": n, "revenue": round2(*v)})).collect::<Vec<_>>(),
        "hourlyTrend": hourly_series(&hourly, false),
        "topProducts": top.iter().take(5).map(|(id, v)| json!({
            "_id": id, "name": names.get(id).cloned().flatten().unwrap_or("Unknown Medicine".into()), "qty_sold": num(v.0), "revenue": round2(v.1),
        })).collect::<Vec<_>>(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;
    use common::testutil::*;
    use serde_json::Value;

    #[test]
    fn dashboard_kpis() {
        let mut conn = crate::db::test_conn();
        let owner = auth::test_session(&conn);
        let today = today_in(store_tz(&conn));
        let at = ds(today) + "T12:00:00.000Z";
        let a = product(&conn, "Aspirin", "Tablets", 5.0, None); // stock 3 <= min 5: low
        let b = product(&conn, "Brufen", "Syrups", 0.0, None); // stock 10 > 0
        let ba = batch(&conn, &a, "A1", 3.0, 10.0, 20.0, Some(&ds(shift(today, 10)))); // expiring soon
        let bb = batch(&conn, &b, "B1", 10.0, 2.0, 5.0, None);
        batch(&conn, &b, "BX", 4.0, 1.0, 5.0, Some("2000-01-01")); // expired: not sellable, still valued
        sale(&conn, "INV-1", &at, "CASH", 100.0, 5.0, 0.0, 105.0, None, &[(&a, &ba, 5.0, 20.0, 10.0, 0.0)]);
        let req = Req::new("GET", "/api/dashboard", json!(null)).with_session(owner);
        let Resp::Json { body, .. } = handle(&mut conn, &req).unwrap().unwrap() else { panic!() };
        let m = &body["metrics"];
        assert_eq!(m["todaySales"], json!(105.0));
        assert_eq!(m["monthlyProfit"], json!(50.0));
        assert_eq!(m["lowStockCount"], json!(1));
        assert_eq!(m["expiringSoonCount"], json!(1));
        assert_eq!(m["inventoryValue"], json!(30.0 + 20.0 + 4.0));
        assert_eq!(body["chartData"].as_array().unwrap().len(), 1);
        assert_eq!(body["chartData"][0]["profit"], json!(50.0));
        assert_eq!(body["topProducts"][0]["name"], json!("Aspirin"));
        assert_eq!(body["paymentMethods"][0]["count"], json!(1));
        let _ = (bb, Value::Null);
    }

    #[test]
    fn dashboard_requires_permission_and_valid_range() {
        let mut conn = crate::db::test_conn();
        assert_eq!(handle(&mut conn, &Req::new("GET", "/api/dashboard", json!(null))).unwrap().unwrap_err().status, 401);
        let req = Req::new("GET", "/api/dashboard", json!(null)).with_query("dateRange", "custom").with_session(auth::test_session(&conn));
        assert_eq!(handle(&mut conn, &req).unwrap().unwrap_err().status, 400);
    }
}
