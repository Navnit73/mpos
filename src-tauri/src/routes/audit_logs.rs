//! GET /api/audit-logs (port of legacy/api/audit-logs).
use super::customers::parse_int;
use crate::api::*;
use crate::{db, util};
use rusqlite::{types::ToSql, Connection};
use serde_json::{json, Value};

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    if req.method != "GET" || req.segs() != ["audit-logs"] {
        return None;
    }
    Some(list(conn, req))
}

fn list(conn: &Connection, req: &Req) -> ApiResult {
    req.require_permission("AUDIT_LOGS", "VIEW")?;
    let page = parse_int(req.q("page")).unwrap_or(1).clamp(1, 500);
    let limit = parse_int(req.q("limit")).unwrap_or(20).clamp(1, 100);
    let mut conds: Vec<String> = vec![];
    let mut vals: Vec<String> = vec![];
    fn add(vals: &mut Vec<String>, conds: &mut Vec<String>, sql: &str, v: String) {
        vals.push(v);
        conds.push(sql.replace('?', &format!("?{}", vals.len())));
    }
    if let Some(u) = req.q("user").filter(|s| !s.is_empty()) {
        add(&mut vals, &mut conds, "a.user_id = ?", u.to_string());
    }
    if let Some(a) = req.q("action").filter(|s| !s.is_empty() && *s != "ALL") {
        add(&mut vals, &mut conds, "a.action LIKE ? ESCAPE '\\'", format!("%{}%", util::escape_like(a)));
    }
    if let Some(m) = req.q("module").filter(|s| !s.is_empty() && *s != "ALL") {
        add(&mut vals, &mut conds, "a.module = ?", m.to_string());
    }
    if let Some(s) = req.q("search").map(str::trim).filter(|s| !s.is_empty()) {
        // every `?` in the template becomes the same numbered placeholder
        add(
            &mut vals,
            &mut conds,
            "(a.action LIKE ? ESCAPE '\\' OR a.module LIKE ? ESCAPE '\\' OR a.ip LIKE ? ESCAPE '\\' OR a.browser LIKE ? ESCAPE '\\'
              OR a.user_id IN (SELECT _id FROM users WHERE name LIKE ? ESCAPE '\\' OR email LIKE ? ESCAPE '\\' LIMIT 200))",
            format!("%{}%", util::escape_like(s)),
        );
    }
    let where_sql = if conds.is_empty() { String::new() } else { format!("WHERE {}", conds.join(" AND ")) };
    let mut params: Vec<&dyn ToSql> = vals.iter().map(|v| v as &dyn ToSql).collect();
    let total = db::count(conn, &format!("SELECT count(*) FROM audit_logs a {where_sql}"), &params)?;
    let (lim, off) = (limit, (page - 1) * limit);
    params.push(&lim);
    params.push(&off);
    let sql = format!(
        "SELECT a.*, u._id AS u_id, u.name AS u_name, u.email AS u_email, u.role AS u_role, u.role_id AS u_role_id,
                u.created_at AS u_created_at, u.updated_at AS u_updated_at
         FROM audit_logs a LEFT JOIN users u ON u._id = a.user_id {where_sql}
         ORDER BY a.timestamp DESC LIMIT ?{} OFFSET ?{}",
        params.len() - 1,
        params.len()
    );
    let mut logs = db::query_all(conn, &sql, &params)?;
    for l in logs.iter_mut() {
        db::fix_row(l, &[], &["before", "after"]);
        let o = l.as_object_mut().unwrap();
        let mut take = |k: &str| o.remove(k).unwrap_or(Value::Null);
        let (id, name, email, role, role_id, c, u) =
            (take("u_id"), take("u_name"), take("u_email"), take("u_role"), take("u_role_id"), take("u_created_at"), take("u_updated_at"));
        o.insert(
            "user_info".into(),
            if id.is_null() { Value::Null } else { json!({ "_id": id, "name": name, "email": email, "role": role, "role_id": role_id, "created_at": c, "updated_at": u }) },
        );
    }
    ok(json!({ "logs": logs, "total": total, "page": page, "pages": (total + limit - 1) / limit }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{audit, auth};

    #[test]
    fn filters_pagination_and_json() {
        let mut conn = db::test_conn();
        let s = auth::test_session(&conn);
        let r = Req::new("POST", "/x", Value::Null).with_session(s.clone());
        audit::log(&conn, &r, "SUPPLIER_CREATE", "SUPPLIERS", None, Some(&json!({"name":"A"})));
        audit::log(&conn, &r, "CUSTOMER_DELETE", "CUSTOMERS", Some(&json!({"n":1})), None);
        audit::log_as(&conn, None, "1.1.1.1", "curl", "LOGIN", "AUTH", None, None);
        let get = |conn: &mut Connection, q: &[(&str, &str)]| {
            let mut r = Req::new("GET", "/api/audit-logs", Value::Null).with_session(s.clone());
            for (k, v) in q {
                r = r.with_query(k, v);
            }
            match handle(conn, &r).unwrap().unwrap() {
                Resp::Json { body, .. } => body,
                _ => panic!(),
            }
        };
        let all = get(&mut conn, &[]);
        assert_eq!((all["total"].as_i64(), all["pages"].as_i64()), (Some(3), Some(1)));
        let sup = get(&mut conn, &[("module", "SUPPLIERS")]);
        assert_eq!(sup["logs"][0]["after"]["name"], "A");
        assert_eq!(sup["logs"][0]["user_info"]["name"], "Test Owner");
        assert_eq!(get(&mut conn, &[("action", "delete")])["total"], 1);
        assert_eq!(get(&mut conn, &[("action", "ALL"), ("module", "ALL")])["total"], 3);
        assert_eq!(get(&mut conn, &[("search", "curl")])["total"], 1);
        assert_eq!(get(&mut conn, &[("search", "test owner")])["total"], 2); // matched through user name
        assert_eq!(get(&mut conn, &[("limit", "2"), ("page", "2")])["logs"].as_array().unwrap().len(), 1);
        assert_eq!(get(&mut conn, &[("page", "abc")])["page"], 1);
        let mut denied = s.clone();
        denied.role = "CUSTOM".into();
        denied.permissions = vec![];
        let r = Req::new("GET", "/api/audit-logs", Value::Null).with_session(denied);
        assert_eq!(handle(&mut conn, &r).unwrap().unwrap_err().status, 403);
    }
}
