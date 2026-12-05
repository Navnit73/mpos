//! /api/onboarding: store name, then business details; the store becomes ACTIVE when details are saved
//! (no subscription step in the desktop app).
use crate::api::*;
use crate::{audit, db, util};
use rusqlite::{params, Connection};
use serde_json::json;

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    let segs = req.segs();
    if segs != ["onboarding"] {
        return None;
    }
    Some(match req.method.as_str() {
        "GET" => get(conn, req),
        "POST" => post(conn, req),
        "PUT" => put(conn, req),
        _ => Err(ApiError::not_found("Not found")),
    })
}

fn get(conn: &Connection, req: &Req) -> ApiResult {
    req.user()?;
    let t = db::query_one(conn, "SELECT 'local' AS id, business_name, country, currency, timezone, status FROM store WHERE id='local'", &[])?;
    ok(json!({ "tenant": t }))
}

fn post(conn: &Connection, req: &Req) -> ApiResult {
    req.require_owner().map_err(|_| ApiError::new(403, "Only account owners can create a store"))?;
    let name = str_field(&req.body, "business_name").unwrap_or("");
    if name.chars().count() < 2 {
        return Err(ApiError::validation("business_name: Business name is required"));
    }
    let n = conn.execute("UPDATE store SET business_name=?, updated_at=? WHERE id='local' AND status='PENDING'", params![name, util::now_iso()])?;
    if n == 0 {
        return Err(ApiError::conflict("This account already belongs to a store"));
    }
    audit::log(conn, req, "STORE_CREATED", "ONBOARDING", None, Some(&json!({ "business_name": name })));
    created(json!({ "tenant_id": "local", "message": "Store created" }))
}

fn put(conn: &Connection, req: &Req) -> ApiResult {
    req.require_owner().map_err(|_| ApiError::new(403, "Only account owners can complete onboarding"))?;
    if req.body["step"].as_str() != Some("business-details") {
        return Err(ApiError::bad_request("Invalid step"));
    }
    let d = &req.body["data"];
    let country = str_field(d, "country").unwrap_or("");
    let timezone = str_field(d, "timezone").unwrap_or("");
    let currency = str_field(d, "currency").unwrap_or("").to_uppercase();
    if country.chars().count() < 2 {
        return Err(ApiError::validation("country: Country is required"));
    }
    if timezone.chars().count() < 2 || timezone.parse::<chrono_tz::Tz>().is_err() {
        return Err(ApiError::validation("timezone: Timezone is required"));
    }
    if !super::account::supported_currency(&currency) {
        return Err(ApiError::validation("currency: Please select a supported currency"));
    }
    // Step 1 (store name) must have happened: an ACTIVE store always has a name.
    let n = conn.execute(
        "UPDATE store SET country=?, currency=?, timezone=?, status='ACTIVE', updated_at=? WHERE id='local' AND business_name IS NOT NULL AND business_name <> ''",
        params![country, currency, timezone, util::now_iso()],
    )?;
    if n == 0 {
        return Err(ApiError::bad_request("Enter your store name first"));
    }
    audit::log(conn, req, "BUSINESS_DETAILS_UPDATED", "ONBOARDING", None, Some(d));
    ok(json!({ "message": "Store updated successfully" }))
}
