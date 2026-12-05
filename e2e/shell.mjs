// End-to-end check of the app shell: first run -> recovery key -> onboarding -> dashboard, login/logout,
// recovery-key reset, multi-tab sign-out, stale-token handling, and custom-role nav/route restrictions.
// Run: node e2e/shell.mjs   (needs the shared `next dev` on :3100 and a devserver binary built with
// `cargo build --features devserver --bin devserver`, copied to /tmp/ui-shell-devserver)
import { chromium } from "playwright";
import { spawn, execSync } from "node:child_process";
import { rmSync } from "node:fs";

const PORT = 4104;
const DIR = "/tmp/medipos-ui-shell";
const BIN = process.env.DEVSERVER_BIN || "/tmp/ui-shell-devserver";
const WEB = process.env.WEB || "http://localhost:3100";
const BACKEND = `http://127.0.0.1:${PORT}`;

let failures = 0;
const check = (cond, msg) => {
  if (!cond) { failures++; console.error("FAIL:", msg); } else console.log("ok  :", msg);
};

try { execSync(`lsof -ti tcp:${PORT} | xargs kill 2>/dev/null`); } catch {}
rmSync(DIR, { recursive: true, force: true });
const server = spawn(BIN, [], { env: { ...process.env, MEDIPOS_DEV_PORT: String(PORT), MEDIPOS_DEV_DIR: DIR }, stdio: "ignore" });
const bridge = async (method, path, body, token, query) =>
  (await fetch(`${BACKEND}/api_call`, { method: "POST", body: JSON.stringify({ method, path, query, body, token }) })).json();
for (let i = 0; i < 50; i++) {
  try { await bridge("GET", "/api/auth/status"); break; } catch { await new Promise((r) => setTimeout(r, 200)); }
}

const OWNER = { name: "Asha Owner", email: "asha@shop.in", password: "ownerpass1" };
const browser = await chromium.launch();
const context = await browser.newContext();
await context.addInitScript((p) => localStorage.setItem("mpos_dev_backend", p), BACKEND);

const errors = [];
const foreign = [];
const watch = (page) => {
  page.on("pageerror", (e) => errors.push(`pageerror: ${e.message}`));
  page.on("console", (m) => {
    if (m.type() === "error" || /Warning:/.test(m.text())) errors.push(`console.${m.type()}: ${m.text()}`);
  });
  page.on("request", (r) => {
    const u = new URL(r.url());
    if (u.pathname.startsWith("/api/") && u.origin === new URL(WEB).origin) foreign.push(r.url()); // must go through the bridge
    if (!["localhost", "127.0.0.1"].includes(u.hostname) && !r.url().startsWith("data:")) foreign.push(r.url());
  });
};
const page = await context.newPage();
watch(page);
const path = (p) => new URL(p.url()).pathname + new URL(p.url()).search;
const waitPath = (p, re, t = 15000) => p.waitForURL((u) => re.test(u.pathname + u.search), { timeout: t });
const navText = async (p) => (await p.locator('nav[aria-label="Main navigation"]').innerText()).replace(/\s+/g, " ");

try {
  // ---- first run: protected route -> login -> register
  await page.goto(`${WEB}/dashboard/`);
  await waitPath(page, /^\/auth\/register\/$/);
  check(true, "unauthenticated /dashboard/ ends on /auth/register/ on a fresh install");

  await page.fill("#register-name", OWNER.name);
  await page.fill("#register-email", OWNER.email);
  await page.fill("#register-password", OWNER.password);
  await page.click('button[type=submit]');
  await page.waitForSelector("text=Save your recovery key");
  const key = (await page.locator("code").innerText()).trim();
  check(/^([A-Z0-9]{4}-){4}[A-Z0-9]{4}$/.test(key), `recovery key shown (${key})`);
  check(await page.getByRole("button", { name: "Continue" }).isDisabled(), "Continue disabled until the key is acknowledged");
  await page.check('input[type=checkbox]');
  await page.getByRole("button", { name: "Continue" }).click();
  await waitPath(page, /^\/onboarding\/create-store\/$/);
  check(true, "recovery key step -> onboarding step 1");

  // reload mid-onboarding keeps the session and the page
  await page.reload();
  await page.waitForSelector("#business-name");
  check(path(page) === "/onboarding/create-store/", "hard reload on onboarding keeps session");

  await page.fill("#business-name", "Test Pharmacy");
  await page.getByRole("button", { name: /Continue to Business Details/ }).click();
  await waitPath(page, /^\/onboarding\/business-details\/$/);
  await page.waitForSelector("#onboarding-country");
  await page.selectOption("#onboarding-country", "India");
  await page.getByRole("button", { name: "Finish setup" }).click();
  await waitPath(page, /^\/dashboard\/$/);
  check(true, "onboarding -> dashboard");
  await page.waitForSelector('nav[aria-label="Main navigation"]');
  check((await navText(page)).includes("Reports") && (await navText(page)).includes("Audit Logs"), "owner sees full nav");
  check(await page.locator("header").innerText().then((t) => /INR/.test(t)), "currency from onboarding (INR) shown in header");

  // onboarding is closed once ACTIVE
  await page.goto(`${WEB}/onboarding/create-store/`);
  await waitPath(page, /^\/dashboard\/$/);
  check(true, "active store bounces /onboarding/* to dashboard");

  // register page is closed after setup
  await page.goto(`${WEB}/auth/register/`);
  await waitPath(page, /^\/auth\/login\/$/);
  check(true, "/auth/register/ redirects to login once the owner exists");

  // ---- login / logout
  await page.fill("#login-email", OWNER.email);
  await page.fill("#login-password", "wrongpass1");
  await page.click('button[type=submit]');
  await page.waitForSelector("text=don't match");
  check(true, "wrong password shows an error and stays on login");
  await page.fill("#login-password", OWNER.password);
  await page.click('button[type=submit]');
  await waitPath(page, /^\/dashboard\/$/);
  check(true, "login -> dashboard");

  await page.goto(`${WEB}/dashboard/products/`);
  await page.waitForSelector('nav[aria-label="Main navigation"]');
  await page.reload();
  await page.waitForSelector('nav[aria-label="Main navigation"]');
  check(path(page) === "/dashboard/products/", "hard reload of a deep dashboard route stays put");

  // multi-tab: signing out in tab 1 signs out tab 2
  const tab2 = await context.newPage();
  watch(tab2);
  await tab2.goto(`${WEB}/dashboard/products/`);
  await tab2.waitForSelector('nav[aria-label="Main navigation"]');
  await page.getByRole("button", { name: "Log out" }).click();
  await waitPath(page, /^\/auth\/login\/$/);
  check(true, "logout -> login page");
  await waitPath(tab2, /^\/auth\/login\/$/, 10000);
  check(true, "second tab follows the sign-out");
  await tab2.close();

  // ---- recovery-key reset
  await page.goto(`${WEB}/auth/forgot-password/`);
  await page.fill("#forgot-email", OWNER.email);
  await page.fill("#reset-key", key.toLowerCase());
  await page.fill("#new-password", "newownerpass2");
  await page.getByRole("button", { name: "Reset password" }).click();
  await page.waitForSelector("text=Save your new key");
  const key2 = (await page.locator("code").innerText()).trim();
  check(key2 !== key, "reset issues a fresh recovery key");
  await page.check('input[type=checkbox]');
  await page.getByRole("button", { name: "Continue" }).click();
  await waitPath(page, /^\/auth\/login\/$/);
  OWNER.password = "newownerpass2";
  await page.fill("#login-email", OWNER.email);
  await page.fill("#login-password", OWNER.password);
  await page.click('button[type=submit]');
  await waitPath(page, /^\/dashboard\/$/);
  check(true, "login with the reset password");

  // old recovery key no longer works
  const badReset = await bridge("POST", "/api/auth/reset-password", { email: OWNER.email, recovery_key: key, password: "whatever123" });
  check(badReset.status === 400, "used recovery key is rejected");

  // ---- custom roles: stock clerk (products + inventory view) and till (POS create only)
  await page.goto(`${WEB}/account/permissions/`);
  const makeRole = async (name, perms) => {
    await page.getByRole("button", { name: /Create Custom Role|Create First Role/ }).first().click();
    await page.fill("#role-name", name);
    for (const p of perms) await page.check(`input[aria-label="${p}"]`);
    await page.getByRole("button", { name: "Save Role & Permissions" }).click();
    await page.waitForSelector(`td:has-text("${name}")`);
  };
  await page.waitForSelector("text=Roles & Permissions");
  await makeRole("Stock Clerk", ["PRODUCTS VIEW", "INVENTORY VIEW"]);
  await makeRole("Till", ["POS CREATE"]);

  await page.goto(`${WEB}/account/users/`);
  const addStaff = async (name, email, role) => {
    await page.getByRole("button", { name: /Add New User/ }).click();
    await page.fill("#new-user-name", name);
    await page.fill("#new-user-email", email);
    await page.fill("#new-user-password", "staffpass1");
    await page.selectOption("#new-user-role", { label: role });
    await page.getByRole("button", { name: "Create Staff User" }).click();
    await page.waitForSelector(`td:has-text("${email}")`);
  };
  await page.waitForSelector("text=Staff & Users");
  await addStaff("Sam Clerk", "sam@shop.in", "Stock Clerk");
  await addStaff("Tia Till", "tia@shop.in", "Till");

  const loginAs = async (email, password) => {
    await page.getByRole("button", { name: "Log out" }).click();
    await waitPath(page, /^\/auth\/login\/$/);
    await page.fill("#login-email", email);
    await page.fill("#login-password", password);
    await page.click('button[type=submit]');
  };
  const settle = async () => { await page.waitForSelector('nav[aria-label="Main navigation"]', { timeout: 15000 }); };
  const expectRedirect = async (from, to, label) => {
    await page.goto(`${WEB}${from}`);
    await waitPath(page, new RegExp(`^${to.replace(/\//g, "\\/")}`), 15000);
    check(true, label);
  };

  await loginAs("sam@shop.in", "staffpass1");
  await waitPath(page, /^\/dashboard\/products\/$/);
  check(true, "clerk without REPORTS lands on /dashboard/products/");
  await settle();
  const clerkNav = await navText(page);
  check(clerkNav.includes("Products") && clerkNav.includes("Stock List"), "clerk nav has Products and Stock List");
  check(!/Reports|Audit Logs|Customers|Launch POS|Overview/.test(clerkNav), `clerk nav hides Reports/Audit/Customers/POS/Overview (${clerkNav})`);
  await expectRedirect("/dashboard/reports/", "/dashboard/products/", "clerk blocked from /dashboard/reports/");
  await expectRedirect("/dashboard/customers/", "/dashboard/products/", "clerk blocked from /dashboard/customers/");
  await expectRedirect("/dashboard/audit-logs/", "/dashboard/products/", "clerk blocked from /dashboard/audit-logs/");
  await expectRedirect("/pos/sell/", "/dashboard/products/", "clerk blocked from /pos/sell/");
  await expectRedirect("/account/users/", "/dashboard/products/", "clerk blocked from /account/users/");
  await expectRedirect("/account/backup/", "/dashboard/products/", "clerk blocked from /account/backup/");
  await page.goto(`${WEB}/account/profile/`);
  await page.waitForSelector("text=Account Profile");
  const acct = (await page.locator('nav[aria-label="Account settings"]').innerText()).replace(/\s+/g, " ");
  check(!/Users & Staff|Permissions|Backup|Activity/.test(acct) && /Profile/.test(acct) && /Security/.test(acct), `clerk account nav shows only Profile/Security (${acct})`);
  await page.goto(`${WEB}/dashboard/products/`);
  await page.waitForSelector('nav[aria-label="Main navigation"]');
  check(true, "clerk can open /dashboard/products/");

  await loginAs("tia@shop.in", "staffpass1");
  await waitPath(page, /^\/pos\/sell\/$/);
  check(true, "POS-only role lands on /pos/sell/ (POS module accepted like the backend)");
  await page.goto(`${WEB}/dashboard/`);
  await waitPath(page, /^\/pos\/sell\//);
  check(true, "POS-only role is sent from /dashboard/ to POS");

  // ---- stale token: password changed from another session ends this one
  await page.evaluate(() => localStorage.removeItem("mpos_session_token")); // the POS screen has no header logout
  await page.goto(`${WEB}/auth/login/`);
  await page.fill("#login-email", OWNER.email);
  await page.fill("#login-password", OWNER.password);
  await page.click('button[type=submit]');
  await waitPath(page, /^\/dashboard\/$/);
  const t2 = (await bridge("POST", "/api/auth/login", { email: OWNER.email, password: OWNER.password })).body.token;
  const chg = await bridge("PUT", "/api/account/security", { currentPassword: OWNER.password, newPassword: "thirdpass33" }, t2);
  check(chg.status === 200, "password change from a second session succeeds");
  await page.goto(`${WEB}/dashboard/products/`);
  await waitPath(page, /^\/auth\/login\/$/);
  check(true, "first session is signed out after the password change elsewhere");

  // ---- bridge edge cases (page is on /auth/login/ with the app's fetch/axios patched)
  const bridged = await page.evaluate(async () => {
    const out = {};
    const r = await fetch(new Request("/api/auth/login", { method: "POST", body: JSON.stringify({ email: "x@y.io", password: "nope" }) }));
    out.requestBody = [r.status, (await r.json()).code]; // body must travel with a Request object
    const ctl = new AbortController();
    const p = fetch("/api/auth/status", { signal: ctl.signal }).then(() => "resolved", (e) => e.name);
    ctl.abort();
    out.fetchAbort = await p;
    return out;
  });
  check(bridged.requestBody[0] === 401 && bridged.requestBody[1] === "invalid_credentials", "fetch(Request) body reaches the backend");
  check(bridged.fetchAbort === "AbortError", "aborted fetch rejects with AbortError");

  check(foreign.length === 0, `no request left the bridge (${foreign.slice(0, 3).join(", ")})`);
  check(errors.length === 0, `no page errors / console errors (${errors.slice(0, 3).join(" | ")})`);
} catch (e) {
  failures++;
  console.error("FAIL: exception", e.message, "\nat url", page.url());
  await page.screenshot({ path: "/tmp/ui-shell-fail.png" }).catch(() => {});
} finally {
  await browser.close();
  server.kill();
}
console.log(failures ? `\n${failures} failure(s)` : "\nall checks passed");
process.exit(failures ? 1 : 0);
