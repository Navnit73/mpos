//! One module per route group. Each exposes `handle(conn, req) -> Option<ApiResult>`:
//! return `None` when the path/method isn't yours, `Some(result)` when it is.
use crate::api::{ApiResult, Req};
use rusqlite::Connection;

pub mod account;
pub mod audit_logs;
pub mod backup;
pub mod categories;
pub mod customers;
pub mod dashboard;
pub mod inventory;
pub mod manufacturers;
pub mod onboarding;
pub mod pos;
pub mod products;
pub mod reports;
pub mod roles;
pub mod suppliers;
pub mod users;

pub type Handler = fn(&mut Connection, &Req) -> Option<ApiResult>;

pub const HANDLERS: &[Handler] = &[
    crate::auth::handle,
    onboarding::handle,
    backup::handle,
    categories::handle,
    manufacturers::handle,
    products::handle,
    inventory::handle,
    pos::handle,
    customers::handle,
    suppliers::handle,
    reports::handle,
    dashboard::handle,
    audit_logs::handle,
    users::handle,
    roles::handle,
    account::handle,
];
