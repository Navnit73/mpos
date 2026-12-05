// First-run + auth/RBAC/backup flow through the dev bridge. Usage: MEDIPOS_DEV_PORT=4102 node e2e/platform.mjs
// (start the devserver on a wiped MEDIPOS_DEV_DIR first). Exits non-zero on the first failed assertion.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const base = `http://127.0.0.1:${process.env.MEDIPOS_DEV_PORT || 4102}/api_call`;
const call = async (method, p, body, token, query) => {
  const r = await fetch(base, { method: "POST", body: JSON.stringify({ method, path: p, body: body ?? null, token, query }) });
  return r.json();
};
const expect = async (label, promise, status, msgPart) => {
  const r = await promise;
  assert.equal(r.status, status, `${label}: expected ${status}, got ${r.status} ${JSON.stringify(r.body)}`);
  if (msgPart) assert.ok(JSON.stringify(r.body).includes(msgPart), `${label}: ${JSON.stringify(r.body)} lacks "${msgPart}"`);
  return r.body;
};

// ---- first run
assert.equal((await call("GET", "/api/auth/status")).body.setup_complete, false);
await expect("register short pw", call("POST", "/api/auth/register", { name: "Asha", email: "owner@shop.in", password: "short" }), 400);
const reg = await expect("register", call("POST", "/api/auth/register", { name: "Asha Rao", email: "Owner@Shop.in", password: "ownerpass1" }), 201);
assert.match(reg.recovery_key, /^([A-Z2-9]{4}-){4}[A-Z2-9]{4}$/);
await expect("second register", call("POST", "/api/auth/register", { name: "Eve Mallory", email: "eve@x.io", password: "evepass123" }), 403);
assert.equal((await call("GET", "/api/auth/status")).body.setup_complete, true);

await expect("bad login", call("POST", "/api/auth/login", { email: "owner@shop.in", password: "nope-nope" }), 401, "invalid_credentials");
const login = await expect("login", call("POST", "/api/auth/login", { email: "OWNER@shop.in", password: "ownerpass1" }), 200);
const owner = login.token;
assert.equal(login.user.role, "OWNER");
assert.ok(!JSON.stringify(login).includes("password_hash"));
assert.equal(login.user.tenant_status, "PENDING");

// ---- onboarding
await expect("details before store name", call("PUT", "/api/onboarding", { step: "business-details", data: { country: "India", timezone: "Asia/Kolkata", currency: "INR" } }, owner), 400, "store name");
await expect("onboarding no auth", call("POST", "/api/onboarding", { business_name: "Shop" }), 403);
await expect("store", call("POST", "/api/onboarding", { business_name: "Asha Pharmacy" }, owner), 201);
await expect("bad currency", call("PUT", "/api/onboarding", { step: "business-details", data: { country: "India", timezone: "Asia/Kolkata", currency: 'INR", name: "x' } }, owner), 400, "currency");
await expect("bad tz", call("PUT", "/api/onboarding", { step: "business-details", data: { country: "India", timezone: "Mars/Base", currency: "INR" } }, owner), 400, "timezone");
await expect("details", call("PUT", "/api/onboarding", { step: "business-details", data: { country: "India", timezone: "Asia/Kolkata", currency: "inr" } }, owner), 200);
assert.equal((await call("GET", "/api/auth/session", null, owner)).body.user.tenant_status, "ACTIVE");
assert.equal((await call("GET", "/api/auth/session", null, "garbage")).body.user, null);

// ---- roles + staff
const rolePerms = [{ module: "POS", action: "VIEW" }, { module: "PRODUCTS", action: "VIEW" }, { module: "CUSTOMERS", action: "VIEW" }];
const role = await expect("role", call("POST", "/api/roles", { name: "Cashier", permissions: rolePerms }, owner), 201);
await expect("role bad module", call("POST", "/api/roles", { name: "Bad", permissions: [{ module: "NOPE", action: "VIEW" }] }, owner), 400);
const adminRole = await expect("admin role", call("POST", "/api/roles", { name: "Manager", permissions: [...rolePerms, { module: "USERS", action: "VIEW" }, { module: "USERS", action: "EDIT" }, { module: "USERS", action: "CREATE" }, { module: "ROLES", action: "CREATE" }, { module: "ROLES", action: "EDIT" }, { module: "ROLES", action: "VIEW" }] }, owner), 201);
await expect("staff", call("POST", "/api/users", { name: "Cash Ier", email: "cash@shop.in", password: "cashpass123", role_id: role._id }, owner), 201);
await expect("manager", call("POST", "/api/users", { name: "Man Ager", email: "mgr@shop.in", password: "mgrpass1234", role_id: adminRole._id }, owner), 201);
await expect("dup staff", call("POST", "/api/users", { name: "Cash Two", email: "CASH@shop.in", password: "cashpass123", role_id: role._id }, owner), 400, "already exists");
const cash = (await expect("cash login", call("POST", "/api/auth/login", { email: "cash@shop.in", password: "cashpass123" }), 200)).token;
const mgr = (await expect("mgr login", call("POST", "/api/auth/login", { email: "mgr@shop.in", password: "mgrpass1234" }), 200)).token;

// cashier: allowed vs denied
await expect("cash products", call("GET", "/api/products", null, cash), 200);
await expect("cash customers list", call("GET", "/api/customers", null, cash), 200);
await expect("cash customer create (POS:VIEW)", call("POST", "/api/customers", { name: "Walk In" }, cash), 201);
for (const [m, p, b] of [
  ["GET", "/api/users"], ["GET", "/api/roles"], ["GET", "/api/audit-logs"], ["GET", "/api/account/activity"],
  ["POST", "/api/users", { name: "Zed Zed", email: "z@z.io", password: "zedzedzed1", role_id: role._id }],
  ["POST", "/api/roles", { name: "Root", permissions: [{ module: "USERS", action: "DELETE" }] }],
  ["GET", "/api/backup/info"], ["POST", "/api/backup/create", { path: "/tmp/x", passphrase: "12345678" }], ["POST", "/api/backup/restore", { path: "/tmp/x", passphrase: "12345678" }],
  ["POST", "/api/backup/export", { path: "/tmp/x.json" }], ["PUT", "/api/onboarding", { step: "business-details", data: {} }],
  ["PUT", "/api/account/profile", { tenant: { business_name: "Hacked" } }], ["PATCH", "/api/account/profile", { currency: "USD" }],
]) await expect(`cash denied ${m} ${p}`, call(m, p, b, cash), 403);
await expect("no token", call("GET", "/api/users", null, null), 401);

// manager (USERS+ROLES edit): no privilege escalation, owner protected
const users = await expect("users list", call("GET", "/api/users", null, mgr), 200);
assert.ok(users.every((u) => !("password_hash" in u) && !("password" in u)));
const ownerRow = users.find((u) => u.role === "OWNER"), cashRow = users.find((u) => u.email === "cash@shop.in"), mgrRow = users.find((u) => u.email === "mgr@shop.in");
await expect("mgr edits owner", call("PUT", `/api/users/${ownerRow._id}`, { name: "Owner X", email: "evil@x.io", password: "takeover123", role_id: "" }, mgr), 403);
await expect("mgr deletes owner", call("DELETE", `/api/users/${ownerRow._id}`, null, mgr), 403);
await expect("mgr role escalate", call("POST", "/api/roles", { name: "Root", permissions: [{ module: "USERS", action: "DELETE" }] }, mgr), 403);
await expect("mgr edit role escalate", call("PUT", `/api/roles/${role._id}`, { name: "Cashier", permissions: [{ module: "SETTINGS", action: "EDIT" }] }, mgr), 403);
await expect("mgr self-role change", call("PUT", `/api/users/${mgrRow._id}`, { name: "Man Ager", email: "mgr@shop.in", role_id: role._id }, mgr), 403, "own role");
await expect("mgr assigns bigger role to cashier", call("PUT", `/api/users/${cashRow._id}`, { name: "Cash Ier", email: "cash@shop.in", role_id: adminRole._id }, mgr), 200); // manager holds all of Manager's perms
await expect("mgr no delete perm", call("DELETE", `/api/users/${mgrRow._id}`, null, mgr), 403);
// cashier now has Manager perms: revert, then check password reset by manager revokes cashier's sessions
await expect("revert cashier role", call("PUT", `/api/users/${cashRow._id}`, { name: "Cash Ier", email: "cash@shop.in", role_id: role._id }, owner), 200);
await expect("cash still ok", call("GET", "/api/products", null, cash), 200);
await expect("mgr resets cashier pw", call("PUT", `/api/users/${cashRow._id}`, { name: "Cash Ier", email: "cash@shop.in", password: "newcash1234", role_id: "" }, mgr), 200);
await expect("cashier session revoked", call("GET", "/api/products", null, cash), 401);
await expect("old pw", call("POST", "/api/auth/login", { email: "cash@shop.in", password: "cashpass123" }), 401);
await expect("new pw", call("POST", "/api/auth/login", { email: "cash@shop.in", password: "newcash1234" }), 200);
await expect("role in use", call("DELETE", `/api/roles/${role._id}`, null, owner), 400, "assigned to");

// ---- customers / suppliers (platform-owned routes)
const cust = await expect("cust", call("POST", "/api/customers", { name: "Ravi Kumar", phone: "999", email: "r@k.io" }, owner), 201);
await expect("cust bad email", call("POST", "/api/customers", { name: "Bad Mail", email: "nope" }, owner), 400);
await expect("cust list huge page", call("GET", "/api/customers", null, owner, { page: "99999999999999", limit: "100" }), 200);
await expect("cust list like escape", call("GET", "/api/customers", null, owner, { q: "%" }), 200);
await expect("cust delete", call("DELETE", `/api/customers/${cust._id}`, null, owner), 200);
const sup = await expect("sup", call("POST", "/api/suppliers", { name: "Acme Pharma" }, owner), 201);
await expect("sup dup", call("POST", "/api/suppliers", { name: "acme pharma" }, owner), 400);
await expect("sup delete", call("DELETE", `/api/suppliers/${sup._id}`, null, owner), 200);
await expect("weird path", call("GET", "/apix/users", null, owner), 404);

// ---- security: password change keeps current session only; throttling
const owner2 = (await call("POST", "/api/auth/login", { email: "owner@shop.in", password: "ownerpass1" })).body.token;
await expect("security wrong", call("PUT", "/api/account/security", { currentPassword: "bad-bad-bad", newPassword: "ownerpass2" }, owner), 400);
await expect("security", call("PUT", "/api/account/security", { currentPassword: "ownerpass1", newPassword: "ownerpass2" }, owner), 200);
await expect("other session revoked", call("GET", "/api/account/profile", null, owner2), 401);
await expect("own session ok", call("GET", "/api/account/profile", null, owner), 200);
for (let i = 0; i < 5; i++) await call("POST", "/api/auth/login", { email: "ghost@x.io", password: "whatever12" });
await expect("throttled", call("POST", "/api/auth/login", { email: "ghost@x.io", password: "whatever12" }), 429, "rate_limited");

// ---- backup / restore through the bridge
const dir = fs.mkdtempSync(path.join(os.tmpdir(), "rp-bk-"));
const bk = path.join(dir, "b.mpbackup");
await expect("backup short pass", call("POST", "/api/backup/create", { path: bk, passphrase: "short" }, owner), 400);
await expect("backup relative path", call("POST", "/api/backup/create", { path: "rel.bak", passphrase: "longenough1" }, owner), 400);
const info = await expect("info", call("GET", "/api/backup/info", null, owner), 200);
await expect("backup over live db", call("POST", "/api/backup/create", { path: info.database, passphrase: "longenough1" }, owner), 400);
await expect("export over live db", call("POST", "/api/backup/export", { path: info.database }, owner), 400);
await expect("backup", call("POST", "/api/backup/create", { path: bk, passphrase: "longenough1" }, owner), 200);
assert.ok(fs.existsSync(bk) && !fs.existsSync(bk + ".partial"));
assert.ok(!fs.readFileSync(bk).subarray(0, 16).toString().startsWith("SQLite format"), "backup must be encrypted");
const ex = path.join(dir, "e.json");
await expect("export", call("POST", "/api/backup/export", { path: ex }, owner), 200);
const exported = JSON.parse(fs.readFileSync(ex, "utf8"));
assert.ok(!JSON.stringify(exported).includes("password_hash") && !JSON.stringify(exported).includes("recovery_key") && !("sessions" in exported.tables) && !("app_meta" in exported.tables));
await expect("post-backup change", call("POST", "/api/customers", { name: "After Backup" }, owner), 201);
await expect("restore wrong pass", call("POST", "/api/backup/restore", { path: bk, passphrase: "wrong-pass-1" }, owner), 400, "Wrong passphrase");
await expect("restore not a backup", call("POST", "/api/backup/restore", { path: ex, passphrase: "longenough1" }, owner), 400);
await expect("restore missing", call("POST", "/api/backup/restore", { path: path.join(dir, "nope"), passphrase: "longenough1" }, owner), 400);
await expect("restore live db", call("POST", "/api/backup/restore", { path: info.database, passphrase: "longenough1" }, owner), 400);
await expect("still works after failures", call("GET", "/api/customers", null, owner), 200);
await expect("restore", call("POST", "/api/backup/restore", { path: bk, passphrase: "longenough1" }, owner), 200);
await expect("old token dead after restore", call("GET", "/api/customers", null, owner), 401);
const re = await expect("login after restore (password as of the backup)", call("POST", "/api/auth/login", { email: "owner@shop.in", password: "ownerpass2" }), 200);
const customers = await expect("customers after restore", call("GET", "/api/customers", null, re.token), 200);
assert.ok(!customers.customers.some((c) => c.name === "After Backup"), "post-backup customer must be gone");

// ---- recovery key reset + account deletion
await expect("reset bad key", call("POST", "/api/auth/reset-password", { email: "owner@shop.in", recovery_key: "AAAA-AAAA-AAAA-AAAA-AAAA", password: "brandnew123" }), 400);
const reset = await expect("reset", call("POST", "/api/auth/reset-password", { email: "owner@shop.in", recovery_key: reg.recovery_key.toLowerCase(), password: "brandnew123" }), 200);
assert.notEqual(reset.recovery_key, reg.recovery_key);
await expect("reset key single-use", call("POST", "/api/auth/reset-password", { email: "owner@shop.in", recovery_key: reg.recovery_key, password: "brandnew456" }), 400);
await expect("reset killed sessions", call("GET", "/api/customers", null, re.token), 401);
const o3 = (await expect("login new pw", call("POST", "/api/auth/login", { email: "owner@shop.in", password: "brandnew123" }), 200)).token;
const s3 = (await call("POST", "/api/auth/login", { email: "mgr@shop.in", password: "mgrpass1234" })).body.token;
await expect("staff delete wrong pw", call("DELETE", "/api/user/account", { password: "nope-nope" }, s3), 403);
await expect("staff delete self", call("DELETE", "/api/user/account", { password: "mgrpass1234" }, s3), 200);
await expect("deleted staff token dead", call("GET", "/api/products", null, s3), 401);
await expect("owner delete", call("DELETE", "/api/user/account", { password: "brandnew123" }, o3), 200);
assert.equal((await call("GET", "/api/auth/status")).body.setup_complete, false);
await expect("re-register after wipe", call("POST", "/api/auth/register", { name: "New Owner", email: "new@shop.in", password: "freshstart1" }), 201);
console.log("platform e2e: all assertions passed");
