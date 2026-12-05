use crate::api::*;
use rusqlite::Connection;

// TODO: port from legacy/api (see the porting brief).
pub fn handle(_conn: &mut Connection, _req: &Req) -> Option<ApiResult> {
    None
}
