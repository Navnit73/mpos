// First-run UI flow in a real browser against the dev bridge. Usage: MEDIPOS_DEV_PORT=4102 node e2e/platform-ui.mjs
// (devserver on a wiped dir; next dev at :3100). Fails on page errors, console errors and wrong landing pages.
import assert from "node:assert/strict";
import { chromium } from "playwright";

const port = process.env.MEDIPOS_DEV_PORT || 4102;
const site = process.env.SITE || "http://localhost:3100";
const bridge = `http://127.0.0.1:${port}/api_call`;
const browser = await chromium.launch();
const ctx = await browser.newContext();
await ctx.addInitScript((p) => localStorage.setItem("mpos_dev_backend", p), `http://127.0.0.1:${port}`);
const page = await ctx.newPage();
const problems = [];
page.on("pageerror", (e) => problems.push(`pageerror: ${e.message}`));
page.on("console", (m) => m.type() === "error" && !/favicon|Failed to load resource/.test(m.text()) && problems.push(`console: ${m.text()}`));

await page.goto(`${site}/auth/register/`);
await page.fill("#register-name", "Asha Rao");
await page.fill("#register-email", "owner@shop.in");
await page.fill("#register-password", "ownerpass1");
await page.click("button[type=submit]");
await page.waitForFunction(() => /[A-Z2-9]{4}(-[A-Z2-9]{4}){4}/.test(document.body.innerText), null, { timeout: 15000 });
const cont = page.getByRole("button", { name: /continue|saved|next|i have/i }).first();
// the recovery key step may require ticking a confirmation first
const box = page.locator("input[type=checkbox]");
if (await box.count()) await box.first().check();
await cont.click();
await page.waitForURL(/onboarding\/create-store/, { timeout: 15000 });
await page.fill("#business-name", "Asha Pharmacy");
await page.click("button[type=submit]");
await page.waitForURL(/onboarding\/business-details/, { timeout: 15000 });

// every timezone / currency the UI offers must be accepted by the backend
const token = await page.evaluate(() => localStorage.getItem("mpos_session_token"));
const opts = async (sel) => page.$$eval(`${sel} option`, (o) => o.map((x) => x.value));
for (const tz of await opts("#onboarding-timezone")) {
  const r = await (await fetch(bridge, { method: "POST", body: JSON.stringify({ method: "PUT", path: "/api/onboarding", token, body: { step: "business-details", data: { country: "India", timezone: tz, currency: "INR" } } }) })).json();
  assert.equal(r.status, 200, `timezone ${tz} rejected: ${JSON.stringify(r.body)}`);
}
for (const cur of await opts("#onboarding-currency")) {
  const r = await (await fetch(bridge, { method: "POST", body: JSON.stringify({ method: "PUT", path: "/api/onboarding", token, body: { step: "business-details", data: { country: "India", timezone: "Asia/Kolkata", currency: cur } } }) })).json();
  assert.equal(r.status, 200, `currency ${cur} rejected: ${JSON.stringify(r.body)}`);
}
await page.selectOption("#onboarding-currency", "INR");
await page.click("button[type=submit]");
await page.waitForURL(/dashboard|pos/, { timeout: 15000 });

// sign out and back in
await page.waitForLoadState("networkidle");
await page.evaluate(() => localStorage.removeItem("mpos_session_token"));
await page.goto(`${site}/auth/login/`);
await page.fill("#login-email", "owner@shop.in");
await page.fill("#login-password", "wrong-password");
await page.click("button[type=submit]");
await page.getByText(/don't match/i).waitFor({ timeout: 10000 });
await page.fill("#login-password", "ownerpass1");
await page.click("button[type=submit]");
await page.waitForURL(/dashboard|pos/, { timeout: 15000 });
await browser.close();
assert.deepEqual(problems, [], problems.join("\n"));
console.log("platform UI e2e: passed");
