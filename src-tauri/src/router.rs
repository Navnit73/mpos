//! Single entry point mirroring the old `fetch('/api/...')` surface: METHOD + path -> handler.
use crate::api::*;
use crate::routes::HANDLERS;
use crate::auth;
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

/// Used by the Tauri command. A panicking handler must not brick the app: the transaction guard rolls back while
/// unwinding, so the connection is still sound and we answer 500 and keep serving (poison is cleared).
pub fn run(db: &std::sync::Mutex<Connection>, req: Req, token: Option<String>) -> Resp {
    let mut conn = db.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| dispatch(&mut conn, req, token.as_deref())));
    drop(conn);
    out.unwrap_or_else(|p| {
        let msg = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_default();
        into_resp(Err(ApiError::internal("router", &format!("handler panicked: {msg}"))))
    })
}
