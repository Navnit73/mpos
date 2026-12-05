//! Request/response types, error type and RBAC helpers shared by all route modules.
//! Mirrors the semantics of the old Next.js route handlers (status codes + `{ error }` bodies).
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Clone, Debug, Serialize)]
pub struct Permission {
    pub module: String,
    pub action: String,
}

#[derive(Clone, Debug)]
pub struct SessionUser {
    pub id: String,
    pub name: String,
    pub email: String,
    pub role: String,
    pub role_id: Option<String>,
    pub permissions: Vec<Permission>,
    pub token: String,
}

fn equivalent_actions(action: &str) -> Vec<String> {
    let up = action.to_uppercase();
    match up.as_str() {
        "UPDATE" | "EDIT" => vec!["UPDATE".into(), "EDIT".into()],
        "VIEW" | "READ" => vec!["VIEW".into(), "READ".into()],
        "CREATE" | "ADD" => vec!["CREATE".into(), "ADD".into()],
        _ => vec![up],
    }
}

impl SessionUser {
    pub fn is_owner(&self) -> bool {
        self.role == "OWNER"
    }
    /// Owners hold every permission (same as rbac.ts).
    pub fn has(&self, module: &str, action: &str) -> bool {
        if self.is_owner() {
            return true;
        }
        let accepted = equivalent_actions(action);
        self.permissions
            .iter()
            .any(|p| p.module == module && accepted.contains(&p.action.to_uppercase()))
    }
    /// Shape of `session.user` the frontend expects.
    pub fn to_json(&self, tenant_status: &str) -> Value {
        json!({
            "id": self.id, "name": self.name, "email": self.email, "role": self.role,
            "role_id": self.role_id, "permissions": self.permissions,
            "tenant_id": "local", "tenant_status": tenant_status, "subscription_lapsed": false,
        })
    }
}

#[derive(Clone, Debug)]
pub struct Req {
    pub method: String,
    /// Path as the frontend wrote it, e.g. `/api/products/abc` (query string removed).
    pub path: String,
    pub query: HashMap<String, String>,
    pub body: Value,
    pub session: Option<SessionUser>,
    pub ip: String,
    pub user_agent: String,
}

impl Req {
    pub fn new(method: &str, path: &str, body: Value) -> Self {
        Req {
            method: method.to_uppercase(),
            path: path.to_string(),
            query: HashMap::new(),
            body,
            session: None,
            ip: "127.0.0.1".into(),
            user_agent: "MediPOS Desktop".into(),
        }
    }
    pub fn with_query(mut self, k: &str, v: &str) -> Self {
        self.query.insert(k.into(), v.into());
        self
    }
    pub fn with_session(mut self, s: SessionUser) -> Self {
        self.session = Some(s);
        self
    }
    /// Path segments after `/api`: `/api/products/abc` -> ["products", "abc"].
    pub fn segs(&self) -> Vec<&str> {
        // strip exactly one leading "/api" segment ("/apix/..." and "/api/api/..." are not API paths)
        self.path
            .strip_prefix("/api")
            .filter(|r| r.is_empty() || r.starts_with('/'))
            .unwrap_or(&self.path)
            .split('/')
            .filter(|s| !s.is_empty())
            .collect()
    }
    pub fn q(&self, key: &str) -> Option<&str> {
        self.query.get(key).map(|s| s.as_str())
    }
    pub fn user(&self) -> Result<&SessionUser, ApiError> {
        self.session.as_ref().ok_or_else(|| ApiError::new(401, "Unauthorized"))
    }
    pub fn require_permission(&self, module: &str, action: &str) -> Result<&SessionUser, ApiError> {
        let u = self.user()?;
        if u.has(module, action) {
            Ok(u)
        } else {
            Err(ApiError::new(403, format!("Forbidden: Missing {action} permission for {module}")))
        }
    }
    pub fn require_any(&self, perms: &[(&str, &str)]) -> Result<&SessionUser, ApiError> {
        let u = self.user()?;
        if perms.iter().any(|(m, a)| u.has(m, a)) {
            Ok(u)
        } else {
            let s: Vec<String> = perms.iter().map(|(m, a)| format!("{m}:{a}")).collect();
            Err(ApiError::new(403, format!("Forbidden: Missing permission ({})", s.join(" or "))))
        }
    }
    /// Role gate; OWNER always passes (same as rbac.checkRole).
    pub fn require_role(&self, roles: &[&str]) -> Result<&SessionUser, ApiError> {
        let u = self.user()?;
        if u.is_owner() || roles.contains(&u.role.as_str()) {
            Ok(u)
        } else {
            Err(ApiError::new(403, "Forbidden: You do not have permission to perform this action"))
        }
    }
    pub fn require_owner(&self) -> Result<&SessionUser, ApiError> {
        let u = self.user()?;
        if u.is_owner() {
            Ok(u)
        } else {
            Err(ApiError::new(403, "Forbidden: Only the store owner can do this"))
        }
    }
}

#[derive(Debug)]
pub enum Resp {
    Json { status: u16, body: Value },
    Binary { bytes: Vec<u8>, content_type: String, filename: String },
}

#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
    pub extra: Option<Value>,
}

impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        ApiError { status, message: message.into(), extra: None }
    }
    pub fn bad_request(m: impl Into<String>) -> Self {
        Self::new(400, m)
    }
    pub fn not_found(m: impl Into<String>) -> Self {
        Self::new(404, m)
    }
    pub fn conflict(m: impl Into<String>) -> Self {
        Self::new(409, m)
    }
    /// 400 with the same wording the old zod handler produced: "Validation failed: field: message".
    pub fn validation(m: impl AsRef<str>) -> Self {
        Self::new(400, format!("Validation failed: {}", m.as_ref()))
    }
    pub fn internal(context: &str, err: &str) -> Self {
        let id = crate::util::log_error(context, err);
        ApiError {
            status: 500,
            message: "An unexpected internal error occurred.".into(),
            extra: Some(json!({ "correlationId": id })),
        }
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(f, msg) = &e {
            if f.code == rusqlite::ErrorCode::ConstraintViolation {
                let m = msg.clone().unwrap_or_default();
                if m.contains("UNIQUE") {
                    return ApiError::conflict("This record already exists. Please use different information.");
                }
                if m.contains("FOREIGN KEY") {
                    return ApiError::conflict("This record is still referenced by other data, so it can't be changed or deleted.");
                }
                if m.contains("CHECK") && m.contains("qty_available") {
                    return ApiError::bad_request("Insufficient stock");
                }
            }
        }
        ApiError::internal("database", &e.to_string())
    }
}

pub type ApiResult = Result<Resp, ApiError>;

pub fn ok(body: Value) -> ApiResult {
    Ok(Resp::Json { status: 200, body })
}
pub fn created(body: Value) -> ApiResult {
    Ok(Resp::Json { status: 201, body })
}
pub fn status(code: u16, body: Value) -> ApiResult {
    Ok(Resp::Json { status: code, body })
}

/// Pull a trimmed non-empty string out of a JSON body field.
pub fn str_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(|v| v.as_str()).map(|s| s.trim()).filter(|s| !s.is_empty())
}
