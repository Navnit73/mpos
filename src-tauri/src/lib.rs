pub mod api;
pub mod audit;
pub mod auth;
pub mod db;
pub mod router;
pub mod routes;
pub mod util;

use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tauri::Manager;

pub struct AppState {
    pub db: Mutex<rusqlite::Connection>,
}

#[derive(Serialize)]
pub struct Binary {
    data_base64: String,
    content_type: String,
    filename: String,
}

#[derive(Serialize)]
pub struct Envelope {
    pub status: u16,
    pub body: Value,
    pub binary: Option<Binary>,
}

/// Runs one API call against the database and shapes the reply for the frontend.
pub fn call(db: &Mutex<rusqlite::Connection>, method: &str, path: &str, query: Option<HashMap<String, String>>, body: Option<Value>, token: Option<String>) -> Envelope {
    let mut req = api::Req::new(method, path, body.unwrap_or(Value::Null));
    req.query = query.unwrap_or_default();
    match router::run(db, req, token) {
        api::Resp::Json { status, body } => Envelope { status, body, binary: None },
        api::Resp::Binary { bytes, content_type, filename } => {
            use base64::Engine;
            Envelope {
                status: 200,
                body: Value::Null,
                binary: Some(Binary { data_base64: base64::engine::general_purpose::STANDARD.encode(bytes), content_type, filename }),
            }
        }
    }
}

/// The single bridge between the frontend and the Rust backend (see src/lib/desktop-api.ts).
#[tauri::command]
async fn api_call(
    state: tauri::State<'_, Arc<AppState>>,
    method: String,
    path: String,
    query: Option<HashMap<String, String>>,
    body: Option<Value>,
    token: Option<String>,
) -> Result<Envelope, String> {
    let state = state.inner().clone();
    tauri::async_runtime::spawn_blocking(move || call(&state.db, &method, &path, query, body, token))
    .await
    .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- native file helpers
// Blob URLs / <a download> / window.open are unreliable in the macOS and Windows webviews, so the UI hands bytes to Rust.

fn decode_b64(data: &str) -> Result<Vec<u8>, String> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(data).map_err(|e| e.to_string())
}

const FILE_EXTS: &[&str] = &["pdf", "csv", "json", "xlsx", "txt"];

fn has_allowed_ext(p: &std::path::Path) -> bool {
    p.extension().and_then(|e| e.to_str()).map_or(false, |e| FILE_EXTS.contains(&e.to_lowercase().as_str()))
}

/// Writes a file the user picked in the native save dialog (exports, receipts). Refuses the app's own data folder.
#[tauri::command]
fn save_file(path: String, data_base64: String) -> Result<(), String> {
    let target = std::path::PathBuf::from(&path);
    if !target.is_absolute() || !has_allowed_ext(&target) {
        return Err("Unsupported file location or type".into());
    }
    if let (Some(dir), Some(parent)) = (util::data_dir(), target.parent()) {
        let parent = parent.canonicalize().map_err(|e| e.to_string())?;
        if parent.starts_with(dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf())) {
            return Err("Choose a folder outside the MediPOS data folder".into());
        }
    }
    let bytes = decode_b64(&data_base64)?;
    let partial = target.with_extension(format!("{}.partial", target.extension().and_then(|e| e.to_str()).unwrap_or("tmp")));
    std::fs::write(&partial, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&partial, &target).map_err(|e| e.to_string())
}

/// Saves a PDF/CSV to a temp folder and opens it with the system viewer (receipt "Open PDF" -> print from there).
#[tauri::command]
fn open_temp_file(name: String, data_base64: String) -> Result<(), String> {
    let safe: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' }).collect();
    let path = std::env::temp_dir().join("medipos-open").join(&safe);
    if !has_allowed_ext(&path) {
        return Err("Unsupported file type".into());
    }
    std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
    std::fs::write(&path, decode_b64(&data_base64)?).map_err(|e| e.to_string())?;
    #[cfg(target_os = "macos")]
    let mut cmd = std::process::Command::new("open");
    #[cfg(target_os = "windows")]
    let mut cmd = {
        let mut c = std::process::Command::new("cmd");
        c.args(["/C", "start", ""]);
        c
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut cmd = std::process::Command::new("xdg-open");
    cmd.arg(&path).spawn().map(|_| ()).map_err(|e| e.to_string())
}

/// Native print dialog. wry implements `print()` on macOS only; elsewhere the page's own `window.print()` works.
#[tauri::command]
fn print_page(window: tauri::WebviewWindow) -> Result<(), String> {
    window.print().map_err(|e| e.to_string())
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let dir = app.path().app_data_dir()?;
            std::fs::create_dir_all(&dir)?;
            util::set_data_dir(dir.clone());
            let conn = db::open(&dir).map_err(|e| {
                util::log_error("startup", &e);
                e
            })?;
            app.manage(Arc::new(AppState { db: Mutex::new(conn) }));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![api_call, save_file, open_temp_file, print_page])
        .run(tauri::generate_context!())
        .expect("error while running MediPOS");
}
