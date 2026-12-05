//! /api/manufacturers, /api/manufacturers/[id] (shares the generic CRUD in categories.rs).
use super::categories::{handle_entity, Spec};
use crate::api::*;
use rusqlite::Connection;

const SPEC: Spec = Spec {
    seg: "manufacturers",
    table: "manufacturers",
    extra: "contact_info",
    label: "Manufacturer",
    name_max: 120,
    create_action: "CREATE_MANUFACTURER",
    edit_action: "EDIT_MANUFACTURER",
};

pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult> {
    handle_entity(conn, req, &SPEC)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;
    use serde_json::json;

    #[test]
    fn manufacturer_create_update() {
        let mut conn = crate::db::test_conn();
        let s = auth::test_session(&conn);
        let r = handle(&mut conn, &Req::new("POST", "/api/manufacturers", json!({"name":"PharmaCorp","contact_info":"x@y"})).with_session(s.clone())).unwrap().unwrap();
        let Resp::Json { status, body } = r else { panic!() };
        assert_eq!((status, body["message"].as_str()), (201, Some("Manufacturer created")));
        let id = body["_id"].as_str().unwrap();
        let e = handle(&mut conn, &Req::new("POST", "/api/manufacturers", json!({"name":"pharmacorp"})).with_session(s.clone())).unwrap().unwrap_err();
        assert_eq!(e.message, "Manufacturer already exists");
        let e = handle(&mut conn, &Req::new("PUT", &format!("/api/manufacturers/{id}"), json!({"name":"x"})).with_session(s)).unwrap().unwrap_err();
        assert_eq!(e.message, "Validation failed: name: Manufacturer name is required");
    }
}
