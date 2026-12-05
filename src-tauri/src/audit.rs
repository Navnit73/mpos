//! Audit trail writes (replaces auditLogger.ts). Failures are logged, never surfaced to the caller.
use crate::api::Req;
use rusqlite::Connection;
use serde_json::Value;

pub fn log(conn: &Connection, req: &Req, action: &str, module: &str, before: Option<&Value>, after: Option<&Value>) {
    let user_id = req.session.as_ref().map(|s| s.id.as_str());
    log_as(conn, user_id, &req.ip, &req.user_agent, action, module, before, after);
}

#[allow(clippy::too_many_arguments)]
pub fn log_as(conn: &Connection, user_id: Option<&str>, ip: &str, browser: &str, action: &str, module: &str, before: Option<&Value>, after: Option<&Value>) {
    let r = conn.execute(
        "INSERT INTO audit_logs (_id, user_id, action, module, before, after, ip, browser, timestamp) VALUES (?,?,?,?,?,?,?,?,?)",
        rusqlite::params![
            crate::util::new_id(), user_id, action, module,
            before.map(|v| v.to_string()), after.map(|v| v.to_string()),
            ip, browser, crate::util::now_iso()
        ],
    );
    if let Err(e) = r {
        crate::util::log_error("audit", &e.to_string());
    }
}
