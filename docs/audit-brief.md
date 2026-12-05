# Audit brief: MediPOS desktop (Rust backend + Next.js UI)

Goal: find and FIX every bug, error and weakness in your scope, file by file. Read every file in scope completely
(no skimming), compare with the original behaviour, run it, and fix it. Parity with the original app is the
spec unless the original was itself wrong.

## Architecture (30 seconds)
Tauri v2 desktop app. UI = Next.js static export (src/). Backend = Rust (src-tauri/src): `router.rs` dispatches
`METHOD /api/...` to modules in `routes/*.rs`; SQLCipher DB, migrations in `src-tauri/migrations/`. The UI calls
`/api/*` via `fetch`/axios; `src/lib/desktop-api.ts` redirects those to Rust. No tenants (one store per install),
no subscriptions/email/payments (deliberately removed). Read docs/porting-brief.md-style conventions in
`src-tauri/src/api.rs`, `db.rs`, `util.rs`: ids are 24-hex strings under `_id`, ISO timestamps, money = REAL round2,
booleans stored 0/1 but emitted true/false.

## The original (reference for parity)
The original TypeScript/Mongo backend is at
`/private/tmp/claude-501/s/104071275249/scratchpad/legacy-src/legacy/` (`api/**/route.ts`, `lib/*.ts`, `auth*.ts`).
The original UI behaviour is what the current `src/` pages expect (they were barely changed).

## Run it for real (do this, don't only read)
1. Backend: `cd src-tauri && export SDKROOT=/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk`
   `cargo build --features devserver --bin devserver` (parallel builds from other agents just wait on a lock),
   then COPY the binary so rebuilds by others can't swap it: `cp target/debug/devserver /tmp/<yourname>-devserver`
   and run `MEDIPOS_DEV_PORT=<unique port 4101-4199> MEDIPOS_DEV_DIR=/tmp/medipos-<yourname> /tmp/<yourname>-devserver &`.
   It speaks `POST /api_call {method,path,query,body,token}` -> `{status, body, binary}` (see `src/bin/devserver.rs`).
   Rebuild + restart it after each Rust change. Wipe your DIR for a fresh first-run state.
2. Frontend: a shared `next dev` is already running at http://localhost:3100 (hot reload). Do NOT run `npm run build`
   (it would clobber the dev server's `.next`) and do not start another `next dev`. Use `npx tsc --noEmit` and
   `npx eslint <your files>`.
3. Drive the UI with the `playwright` node library (already installed, chromium downloaded): headless, one browser
   of your own. Before navigating: `await context.addInitScript(p => localStorage.setItem('mpos_dev_backend', p), 'http://127.0.0.1:<yourport>')`.
   Put repeatable scripts in `e2e/<yourarea>.mjs` with real assertions (exit non-zero on failure) and listen for
   `page.on('pageerror')` / `console` errors: any uncaught error or React warning is a bug to fix.
   Tauri-only features (native file dialogs) can't run in a browser: review those by reading.
4. Seeding data is fastest straight through the bridge with curl/fetch: first `POST /api/auth/register`, then
   `POST /api/auth/login` (returns `token`; pass it as `token` in later calls), then create categories,
   manufacturers, products, batches (`/api/inventory/batches`), customers, sales (`/api/pos/sell`), etc.

## What to hunt
Backend: wrong status codes/messages vs original, missing or weaker validation, missing permission checks, data
leaks (password_hash, recovery key), SQL mistakes (wrong column, NULL handling, LIKE escaping, COLLATE, integer vs
real division, ORDER BY ties, pagination off-by-one), string-formatted SQL (injection), panics (`unwrap`, `[..]`
slicing, `as` casts on user input, non-UTF8 boundaries), partial writes (anything multi-row not in a transaction),
race/oversell, timezone/date bugs, unbounded queries, missing indexes, N+1.
Frontend: uncaught runtime errors, React hook mistakes (deps, stale state, effects loops), wrong/missing API field
usage vs what Rust returns, broken links/routes under static export (trailing slashes, `?id=` pages), forms that
don't submit/validate, loading/error states that hang, double-submit, dead code/imports, accessibility basics
(labels, focus, keyboard), TypeScript/ESLint problems, leftover references to removed features
(subscription, billing, email, Razorpay, tenant, Mongo, 2FA is a pre-existing "coming soon" card: leave it).

## Rules
* Fix what you find, minimal and surgical; keep the design system and behaviour. Add/extend tests for each real
  bug (Rust unit tests with `db::test_conn()`; Playwright scripts for UI).
* Stay inside your scope. If a fix needs a shared file (`api.rs`, `db.rs`, `util.rs`, `components/ui/*`, `desktop-api.ts`),
  re-read it right before editing, make the smallest edit, and mention it in your report. Other agents edit in
  parallel. Never revert someone else's change.
* New migrations (forward-only, never edit applied ones): number from your range. No git commands.
* Don't "fix" intentional removals or the design decisions above.
* Final report (concise): bugs found and fixed (file:line, one line each), bugs found but NOT fixed (why), things
  you could not verify, tests added and their results.
