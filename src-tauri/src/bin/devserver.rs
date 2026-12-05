//! Dev/test only (`--features devserver`): serves the same API the Tauri command serves, over HTTP, so the
//! UI can be exercised with a normal browser. Never part of the shipped app.
//!   MEDIPOS_DEV_PORT (default 4010)   MEDIPOS_DEV_DIR (default <tmp>/medipos-dev)
use medipos_lib::{call, db, util};
use std::sync::Mutex;

fn main() {
    // Fixed key: dev data only, and it avoids the OS keychain prompt.
    std::env::set_var("MEDIPOS_DB_KEY", "cd".repeat(32));
    let port = std::env::var("MEDIPOS_DEV_PORT").unwrap_or_else(|_| "4010".into());
    let dir = std::env::var("MEDIPOS_DEV_DIR").map(std::path::PathBuf::from).unwrap_or_else(|_| std::env::temp_dir().join("medipos-dev"));
    std::fs::create_dir_all(&dir).unwrap();
    util::set_data_dir(dir.clone());
    let conn = db::open(&dir).expect("open db");
    let state = Mutex::new(conn);
    let server = tiny_http::Server::http(format!("127.0.0.1:{port}")).expect("bind");
    eprintln!("devserver on http://127.0.0.1:{port}  data: {}", dir.display());
    let cors = |r: tiny_http::Response<std::io::Cursor<Vec<u8>>>| {
        r.with_header("Access-Control-Allow-Origin: *".parse::<tiny_http::Header>().unwrap())
            .with_header("Access-Control-Allow-Headers: content-type".parse::<tiny_http::Header>().unwrap())
            .with_header("Access-Control-Allow-Methods: POST, OPTIONS".parse::<tiny_http::Header>().unwrap())
    };
    for mut req in server.incoming_requests() {
        if req.method() == &tiny_http::Method::Options {
            let _ = req.respond(cors(tiny_http::Response::from_data(Vec::new())));
            continue;
        }
        let mut raw = String::new();
        let _ = req.as_reader().read_to_string(&mut raw);
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap_or_default();
        let query = v["query"].as_object().map(|o| o.iter().filter_map(|(k, x)| Some((k.clone(), x.as_str()?.to_string()))).collect());
        let env = call(
            &state,
            v["method"].as_str().unwrap_or("GET"),
            v["path"].as_str().unwrap_or("/"),
            query,
            v.get("body").cloned().filter(|b| !b.is_null()),
            v["token"].as_str().map(String::from),
        );
        let body = serde_json::to_vec(&env).unwrap();
        let _ = req.respond(cors(tiny_http::Response::from_data(body).with_header("Content-Type: application/json".parse::<tiny_http::Header>().unwrap())));
    }
}
