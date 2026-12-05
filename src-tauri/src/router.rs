//! Single entry point mirroring the old `fetch('/api/...')` surface: METHOD + path -> handler.
use crate::api::*;
use crate::routes::HANDLERS;
use crate::{auth, util};
use rusqlite::Connection;
use serde_json::{json, Value};

pub fn dispatch(conn: &mut Connection, mut req: Req, token: Option<&str>) -> Resp {
    req.session = token.filter(|t| !t.is_empty()).and_then(|t| auth::resolve_session(conn, t));
    for h in HANDLERS {
        if let Some(res) = h(conn, &req) {
            return into_resp(res);
        }
    }
    into_resp(Err(ApiError::not_found("Not found")))
}

fn into_resp(r: ApiResult) -> Resp {
    match r {
        Ok(resp) => resp,
        Err(e) => {
            let mut body = json!({ "error": e.message });
            if let (Some(Value::Object(extra)), Some(obj)) = (e.extra, body.as_object_mut()) {
                obj.extend(extra);
            }
            Resp::Json { status: e.status, body }
        }
    }
}

/// Mutex-poison safe helper used by the Tauri command.
pub fn run(db: &std::sync::Mutex<Connection>, req: Req, token: Option<String>) -> Resp {
    match db.lock() {
        Ok(mut conn) => dispatch(&mut conn, req, token.as_deref()),
        Err(_) => {
            util::log_error("router", "database mutex poisoned");
            into_resp(Err(ApiError::new(500, "An unexpected internal error occurred.")))
        }
    }
}
