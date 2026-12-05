# Porting brief: Next.js/Mongo route -> Rust/SQLite handler

MediPOS is becoming an offline desktop app (Tauri v2 + Rust + SQLCipher). The frontend keeps calling
`/api/...` exactly as before; a shim sends `{method, path, query, body, token}` to one Tauri command, and
`src-tauri/src/router.rs` dispatches to the module that owns the path. **Your job: port the legacy
TypeScript route handlers assigned to you (in `legacy/api/...`) into your Rust module(s), with identical
behaviour and identical JSON response shapes.**

## Read first
`src-tauri/src/api.rs` (Req, Resp, ApiError, RBAC helpers), `db.rs` (query_all/query_one/fix_row/count),
`util.rs` (new_id, now_iso, round2, store_today, is_expired, escape_like), `audit.rs`, `auth.rs`
(test_session, hash_password/verify_password/revoke_user_sessions), `migrations/0001_init.sql` (the schema),
`routes/onboarding.rs` and `routes/backup.rs` (finished examples of a module with tests), and the legacy
helpers in `legacy/lib/` (rbac.ts, validations.ts, posMath.ts, storeTime.ts, reports/*).

## Contract
* Module signature: `pub fn handle(conn: &mut Connection, req: &Req) -> Option<ApiResult>`. Return `None` if
  the method/path isn't yours; otherwise `Some(result)`. Match on `req.method.as_str()` and `req.segs()`
  (path segments after `/api`, e.g. `["products", id, "logs"]`).
* **Same status codes, same `{ "error": "..." }` messages, same success bodies** as the legacy route. Read the
  legacy handler line by line. Reuse the exact error strings.
* Permissions: same checks as legacy (`req.require_permission("PRODUCTS","VIEW")`, `require_any`, `require_role`).
  Order matters: auth/permission check first.
* **Single store per install**: there is no tenant. Ignore every `tenant_id` filter. Don't emit `tenant_id`
  unless the UI reads it. No subscription/billing logic: `subscription_lapsed` is always false.
* IDs: 24-hex strings, emitted under `_id` (use `util::new_id()`; legacy `/^[0-9a-f]{24}$/` validations still hold).
  Timestamps: ISO strings via `util::now_iso()` (same text a JS Date serialises to). Dates that legacy stored
  as plain `yyyy-MM-dd` strings (batch `expiry_date`) stay strings. Booleans are INTEGER 0/1 in SQLite but
  must be JSON true/false in responses (`db::fix_row`). JSON columns (e.g. roles.permissions) are TEXT.
* Money is REAL rounded with `util::round2` (port of posMath.round2). Keep the legacy arithmetic and rounding
  order **exactly** (flat 5% POS tax, per-line discount, etc.).
* Where Mongo omitted a missing field, returning `null` is fine. Where the UI sorts/aggregates, keep the
  legacy ordering and tie-breakers. `$lookup` joins become SQL JOINs; the joined object keeps the same nested
  shape the legacy route returned (e.g. products carry `category` and `manufacturer` objects, `total_stock`).
* Validation: port the zod schemas by hand (trim, lengths, enums, number coercion, defaults). Failures:
  `ApiError::validation("field: message, field2: message")` (legacy joined issues with ", ").
* Writes that touch several rows (sales, stock changes, deletes with side effects) go in ONE transaction:
  `let tx = conn.transaction()?; ... tx.commit()?;`. Never leave half-applied state. Keep concurrency guards
  (e.g. `UPDATE ... WHERE qty_available >= ?` and check rows changed).
* Audit: wherever legacy used `withAuditLog(action, module, ...)` or `logAuditDirectly`, call
  `audit::log(conn, req, ACTION, MODULE, before, after)` after a successful write (same action/module names).
* Errors from rusqlite convert automatically (`?`): UNIQUE violations become 409.
* Cut features (do NOT port, skip silently): Razorpay/subscription/billing, email sending, OTP/forgot password,
  webhooks, rate limiting, scheduled/emailed reports, tenant management.
* Auth is already built (`/api/auth/*`, `/api/onboarding`, `/api/backup/*`), don't touch it.

## Rules of the road
* Edit ONLY your own files in `src-tauri/src/routes/` (plus your own migration files and, if you need one,
  submodules in `src-tauri/src/routes/<yourmodule>/`). Do not edit `mod.rs`, `api.rs`, `db.rs`, `auth.rs`,
  `util.rs`, `lib.rs`, `router.rs` or the frontend. If you truly need a change in a shared file, make the smallest
  possible edit and say so in your report.
* Schema gaps: add a new migration file `src-tauri/migrations/00NN_<name>.sql` in YOUR number range
  (ALTER TABLE ... ADD COLUMN, new indexes/tables). Never edit `0001_init.sql`. Migrations are forward-only.
* New crates: add one line to `[dependencies]` in `src-tauri/Cargo.toml` (re-read the file right before editing;
  others may edit it too). Prefer crates already present. Pure-Rust only (no system libraries).
* Build with `cd src-tauri && export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk` first
  (the default macOS 27 SDK breaks the linker). Run `cargo test <your_module>` and `cargo check`. Other agents
  build in the same `target/` dir, so a "waiting for file lock" pause is normal: just wait. Don't `cargo clean`.
* **Tests are required**: unit tests in your module using `db::test_conn()` + `auth::test_session(&conn)`
  (see `routes/backup.rs`). Cover the business-critical paths (happy path, validation error, permission
  denied, and the tricky logic: stock, totals, pagination, filters).
* No `git` commands (the lead commits). Don't leave stub code, `todo!()` or `unimplemented!()`.
* Final report (short): which legacy routes you ported -> which Rust handler, any intentional deviation, any
  schema/migration/Cargo changes, test results.
