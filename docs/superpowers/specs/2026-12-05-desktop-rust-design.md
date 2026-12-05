# MediPOS Desktop: offline-first Tauri + Rust + SQLite

## Intent
A pharmacy installs MediPOS on its own computer and runs billing, GST, inventory, customers, suppliers, invoices and reports with no internet and no hosted server. Deliverables: Windows `.exe` installer, macOS `.dmg` (Apple Silicon + Intel), Linux bundle as bonus. The current UI and workflows stay as they are.

## Goals
- Every existing feature that is not on the cut list works offline, backed by local SQLite.
- Business logic and all DB access live in Rust. No Node runtime ships in the app.
- Data survives crashes and app updates. Backup, restore and export/import exist.
- Frontend changes are limited to the API shim, auth guards and removed screens.

## Non-goals / anti-goals
- No cloud sync, no multi-device, no multi-shop per install.
- No payments, subscriptions, email, analytics, cron scheduler (all deleted, not stubbed).
- A rewrite that changes how the UI looks or flows is a failure even if it works.
- Not porting MongoDB data. Fresh install starts empty (a one-off Mongo-to-SQLite import is out of scope unless asked).

## Cut list (user decision: not making money)
Razorpay, subscription/billing/verification screens and routes, Resend email and email logs, forgot/reset-password-by-email, Microsoft Clarity, Agenda cron jobs and scheduled report emails, webhooks, rate-limit collection, tenants/register/onboarding-as-signup.

## Approaches
- **A. Rust rewrite behind a thin shim (chosen).** Next.js exported statically; the axios `api` helper (`src/lib/api.ts`) is swapped for an `invoke` transport, so pages keep calling the same paths. 51 routes become Rust commands over `rusqlite`.
- B. Bundle Node + Next server + SQLite. Rejected: not a Rust backend, large installer.
- C. Hybrid TS routes over IPC. Rejected: two backends to maintain.

## Architecture
- `src-tauri/` Rust crate, modules per domain: `db` (pool, migrations, backup), `auth` (argon2id, session in memory, RBAC from `src/lib/rbac.ts`), `commands/*` (one file per route group: products, inventory, pos, customers, suppliers, categories, manufacturers, users, roles, reports, dashboard, settings, audit), `invoice` (PDF), `csv`.
- SQLite in the OS app-data dir, WAL mode, foreign keys on, versioned migrations (`refinery`/embedded SQL), every multi-row write (sale, stock adjust, batch receive) in one transaction. Money stored as integer minor units.
- Mongo collections map to tables: users, roles, products, batches, sales, sale_items, payments, customers, suppliers, categories, manufacturers, stock_movements, audit_logs, settings. `tenants` collapses into one `settings` row.
- Frontend: `api` helper maps `METHOD /path` to a command name + args; same JSON shapes as today's routes so page code is untouched. The 4 server-side `auth()` layouts become a client guard. The 3 `[id]` pages move to static-export-safe routing (query param or catch-all). `pdfkit` output replaced by a Rust PDF crate. CSP tightened (no third-party hosts).
- Auth: first-run setup screen creates the owner and a one-time recovery key; later logins are local. Owner can reset staff passwords; recovery key resets the owner.

## Staging
1. Tauri scaffold, static export, SQLite + migrations, auth/roles, shim, CI.
2. Catalog + inventory + POS/GST + invoices.
3. Customers, suppliers, reports, dashboard, audit logs, settings.
4. Backup/restore/export, CSV bulk import, updater, installer polish.
Each stage ends with a runnable app.

## Builds
- `.dmg`: built locally on Apple Silicon (and universal via CI).
- `.exe` (NSIS) and Linux: GitHub Actions matrix on `Navnit73/mpos`; artifacts downloadable from the run. Unsigned unless certificates are supplied (Windows SmartScreen / macOS Gatekeeper warnings expected).

## Left to the builder
Crate choices (PDF, migrations), command naming, exact route-to-table schema, test layout.

## Builder-check calls (mine, adjustable)
Invoices/receipts keep current layout; currency/region settings stay local; app updates ship as new installers first, auto-updater later if wanted.

## Builder-check answers (my calls, adjustable)
- **Route inventory:** builder derives keep/cut from `src/app/api` using the cut list. Cut routes: account/billing, account/subscription*, auth/forgot-password, auth/reset-password, auth/register (replaced by first-run setup), webhooks/razorpay, settings/reports* scheduling parts. Nav items pointing at cut screens are removed; nothing else in the UI changes.
- **Serialization contract:** the shim returns the exact JSON the current routes return. IDs are UUID strings emitted under the existing `_id` key. Money is stored as integer paise and converted to the decimal numbers the UI expects at the Rust serialization boundary (one place). GST %, quantity and discount % stay as REAL.
- **Stock/GST math:** `src/lib/posMath.ts` and the route logic are the spec. Port exactly, including rounding, with golden-vector parity tests generated from the TS. Known bugs found are reported, not silently fixed. Batch selection, GST inclusive/exclusive and invoice numbering behave as in the current code.
- **Upgrades:** migrations are forward-only; the app auto-copies the DB to a backups folder before any migration; DB lives in the OS app-data dir and the NSIS uninstaller keeps user data by default.

## Open for the user
Encryption at rest, session persistence across restarts, login lockout.
