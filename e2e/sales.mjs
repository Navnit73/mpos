// End-to-end: seed via the bridge, then sell -> invoices -> reports -> dashboard -> audit logs, asserting the
// numbers agree across screens. Run: node e2e/sales.mjs  (needs the devserver and `next dev` running)
//   BACKEND=http://127.0.0.1:4106 FRONT=http://localhost:3100 node e2e/sales.mjs
// Use a fresh backend data dir: it registers the owner account.
import { chromium } from "playwright";
import { readFile } from "node:fs/promises";

const BACKEND = process.env.BACKEND || "http://127.0.0.1:4106";
const FRONT = process.env.FRONT || "http://localhost:3100";
let failures = 0;
const ok = (cond, msg) => {
  if (cond) console.log(`  ok   ${msg}`);
  else {
    failures++;
    console.error(`  FAIL ${msg}`);
  }
};
const eq = (a, b, msg) => ok(JSON.stringify(a) === JSON.stringify(b), `${msg} (got ${JSON.stringify(a)}, want ${JSON.stringify(b)})`);

let token = null;
async function api(method, path, body, query = {}) {
  const r = await fetch(`${BACKEND}/api_call`, { method: "POST", body: JSON.stringify({ method, path, query, body: body ?? null, token }) });
  return r.json();
}
const must = async (method, path, body, query) => {
  const e = await api(method, path, body, query);
  if (e.status >= 300) throw new Error(`${method} ${path} -> ${e.status} ${JSON.stringify(e.body)}`);
  return e.body;
};

// same formulas as src/lib/posMath.ts
const round2 = (n) => Math.round((n + Number.EPSILON) * 100) / 100;
const lineAmount = (p, q, d) => round2(p * q * (1 - d / 100));
function totals(lines, billPct) {
  const subtotal = round2(lines.reduce((s, a) => s + a, 0));
  const discount = round2(subtotal * (billPct / 100));
  const after = round2(subtotal - discount);
  const tax = round2(after * 0.05);
  return { subtotal, discount, tax, total: round2(after + tax) };
}
const num = (s) => Number(String(s).replace(/[^0-9.\-]/g, ""));
const day = (offset) => new Date(Date.now() + offset * 864e5).toISOString().slice(0, 10);

// ------------------------------------------------------------------ seed
await must("POST", "/api/auth/register", { name: "Owner One", email: "owner@e2e.test", password: "supersecret1" });
token = (await must("POST", "/api/auth/login", { email: "owner@e2e.test", password: "supersecret1" })).token;
await must("POST", "/api/onboarding", { business_name: "E2E Pharmacy" });
await must("PUT", "/api/onboarding", { step: "business-details", data: { country: "India", timezone: "Asia/Kolkata", currency: "USD" } });
const cat = (await must("POST", "/api/categories", { name: "Tablets" }))._id;
const man = (await must("POST", "/api/manufacturers", { name: "Acme Labs" }))._id;
const mkProduct = async (name, barcode) =>
  (await must("POST", "/api/products", { name, barcode, category_id: cat, manufacturer_id: man, unit_of_measure: "strip", minimum_stock: 5, status: "ACTIVE" }))._id;
const para = await mkProduct("Paracetamol 500mg", "8901001");
const ibu = await mkProduct("Ibuprofen 400mg", "8901002");
const batch = (product, no, qty, cost, sell, expiry) =>
  must("POST", "/api/inventory/batches", { product_id: product, batch_number: no, qty_available: qty, cost_price: cost, selling_price: sell, expiry_date: expiry });
// two batches of Paracetamol: the later-expiring one is created first, FEFO must still pick LATE-vs-EARLY by date
await batch(para, "LATE", 50, 2, 10.05, day(400));
await batch(para, "EARLY", 20, 2, 9.99, day(60));
await batch(ibu, "IB1", 5, 3, 7.5, day(300));
const cust = (await must("POST", "/api/customers", { name: "Asha Verma", phone: "9990001111" }))._id;
const paraBatches = (await must("GET", "/api/pos/search", null, { q: "8901001" }))[0].batches;
eq(paraBatches.map((b) => b.batch_number), ["EARLY", "LATE"], "search returns batches in FEFO order");

// ------------------------------------------------------------------ browser
const browser = await chromium.launch();
const context = await browser.newContext({ acceptDownloads: true, viewport: { width: 1440, height: 900 } });
await context.addInitScript(([b, t]) => {
  localStorage.setItem("mpos_dev_backend", b);
  localStorage.setItem("mpos_session_token", t);
}, [BACKEND, token]);
const page = await context.newPage();
const problems = [];
page.on("pageerror", (e) => problems.push(`pageerror: ${e.message}`));
page.on("console", (m) => {
  if (m.type() === "error" || /warning/i.test(m.text())) problems.push(`console ${m.type()}: ${m.text()}`);
});

const cartTotal = async () => num(await page.locator("text=Payable total").locator("xpath=following-sibling::span").innerText());

console.log("sell screen");
await page.goto(`${FRONT}/pos/sell/`);
const search = page.getByRole("combobox", { name: /Search medicines/ });
await search.waitFor();
// scanner-style: whole barcode then Enter with no pause
await search.pressSequentially("8901001", { delay: 0 });
await search.press("Enter");
await page.getByText("#EARLY").first().waitFor();
ok((await page.locator("li", { hasText: "#EARLY" }).count()) === 1, "barcode scan adds the earliest-expiry batch to the cart");
eq(await search.inputValue(), "", "search box cleared after a scan");
// same scan again increments the same line
await search.pressSequentially("8901001");
await search.press("Enter");
await page.waitForFunction(() => document.querySelector('input[aria-label^="Quantity of Paracetamol"]')?.value === "2");
ok(true, "second scan increments qty");
// add another product by name with the keyboard only
await search.pressSequentially("ibup");
await page.getByText("Ibuprofen 400mg").first().waitFor();
await search.press("Enter"); // single hit -> auto add
await page.locator("li", { hasText: "Ibuprofen 400mg" }).waitFor();
// qty / discounts
const qty = page.getByLabel("Quantity of Paracetamol 500mg", { exact: true });
await qty.fill("3");
await page.getByLabel("Discount percent for Paracetamol 500mg", { exact: true }).fill("10");
await page.locator("#bill-discount").fill("5");
const lines = [lineAmount(9.99, 3, 10), lineAmount(7.5, 1, 0)];
const exp = totals(lines, 5);
eq(await cartTotal(), exp.total, "cart total equals posMath total");
// qty over stock is capped
await page.getByLabel("Quantity of Ibuprofen 400mg", { exact: true }).fill("99");
eq(await page.getByLabel("Quantity of Ibuprofen 400mg", { exact: true }).inputValue(), "5", "qty capped at stock");
await page.getByLabel("Quantity of Ibuprofen 400mg", { exact: true }).fill("1");

// server-side rejection must show in the payment modal: drain stock behind the cart's back
const early = paraBatches[0]._id;
await must("POST", "/api/inventory/adjust", { batch_id: early, movement_type: "DAMAGE", quantity: -19, notes: "e2e" });
await page.keyboard.press("F9");
const dlg = page.getByRole("dialog", { name: "Complete payment" });
await dlg.waitFor();
await page.keyboard.press("3"); // UPI
await page.keyboard.press("Enter");
await dlg.getByText(/Insufficient stock for Paracetamol 500mg: only 1 left, 3 requested/).waitFor();
ok(true, "insufficient stock error is displayed");
await must("POST", "/api/inventory/adjust", { batch_id: early, movement_type: "RETURN", quantity: 19, notes: "e2e restore" });
// customer picker + retry with a different method; double Enter must bill once
await page.keyboard.press("Escape");
await dlg.waitFor({ state: "detached" });
await page.keyboard.press("F3");
await page.getByRole("combobox", { name: /Search customer/ }).pressSequentially("asha");
await page.getByRole("option", { name: /Asha Verma/ }).waitFor();
await page.keyboard.press("Enter");
await page.getByText("Asha Verma").first().waitFor();
eq(await cartTotal(), exp.total, "total unchanged after picking customer");
await page.keyboard.press("F9");
await dlg.waitFor();
await page.keyboard.press("2"); // card
await page.keyboard.press("Enter");
await page.keyboard.press("Enter");
const receipt = page.getByRole("dialog", { name: "Sale receipt" });
await receipt.waitFor();
await receipt.getByText(/Invoice INV-/).first().waitFor();
const invoiceNo = (await receipt.getByText(/^Invoice INV-/).first().innerText()).replace("Invoice ", "");
const rText = await receipt.innerText();
ok(rText.includes("Paid via CARD"), "receipt shows payment method");
ok(num(await receipt.getByText("Net total:").locator("xpath=following-sibling::span").first().innerText()) === exp.total, "receipt net total equals cart total");
ok(rText.includes("Asha Verma"), "receipt shows customer");
await page.waitForFunction(() => !document.querySelector("button[aria-label='Close receipt']:disabled"));
const openPdf = receipt.getByRole("button", { name: /Open PDF/ });
await page.waitForFunction(() => [...document.querySelectorAll("button")].find((b) => /Open PDF/.test(b.textContent))?.disabled === false, null, { timeout: 15000 });
ok(await openPdf.isEnabled(), "PDF is ready (blob) without any network URL");
await page.emulateMedia({ media: "print" });
ok(await page.locator("#receipt-print").isVisible(), "print media: receipt copy visible");
ok((await page.locator("#receipt-print").innerText()).includes(invoiceNo), "print copy has the invoice");
eq(await page.getByRole("combobox", { name: /Search medicines/ }).isVisible(), false, "print media: rest of the sell screen hidden");
await page.emulateMedia({ media: "screen" });
await page.keyboard.press("Escape");
await receipt.waitFor({ state: "detached" });
eq(await page.getByText("Cart is empty").count(), 1, "cart cleared after sale");
const sales = (await must("GET", "/api/pos/invoices")).invoices;
eq(sales.length, 1, "double Enter billed exactly once");
eq(sales[0].total, exp.total, "Rust-billed total equals UI total");
eq([sales[0].subtotal, sales[0].discount, sales[0].tax], [exp.subtotal, exp.discount, exp.tax], "subtotal/discount/tax match posMath");
const stockNow = (await must("GET", "/api/pos/search", null, { q: "8901001" }))[0].batches.find((b) => b.batch_number === "EARLY").qty_available;
eq(stockNow, 17, "stock decremented by qty sold");

// a few more sales through the bridge for report coverage
const sell = (items, method, discount = 0, key) =>
  must("POST", "/api/pos/sell", { items, payment_method: method, discount, idempotency_key: key });
const lateB = paraBatches[1]._id;
const s2 = await sell([{ product_id: para, batch_id: lateB, qty: 4, discount: 0 }], "CASH", 0, "e2e-key-0001");
const s2b = await sell([{ product_id: para, batch_id: lateB, qty: 4, discount: 0 }], "CASH", 0, "e2e-key-0001");
eq(s2b.duplicate, true, "idempotent retry returns the same sale");
eq(s2b.invoice_no, s2.invoice_no, "same invoice number on retry");
await sell([{ product_id: para, batch_id: lateB, qty: 1, discount: 50 }], "OTHER");
const all = (await must("GET", "/api/pos/invoices")).invoices;
const grand = round2(all.reduce((s, i) => s + i.total, 0));
eq(all.length, 3, "three invoices exist");

console.log("invoices page");
await page.goto(`${FRONT}/pos/invoices/`);
await page.getByText(invoiceNo).waitFor();
eq(await page.locator("tbody tr").count(), 3, "invoice rows");
await page.getByPlaceholder("Search invoice # or payment...").fill("card");
await page.waitForFunction(() => document.querySelectorAll("tbody tr").length === 1);
ok((await page.locator("tbody tr").innerText()).includes("Asha Verma"), "payment-method search finds the card sale with its customer");
await page.getByPlaceholder("Search invoice # or payment...").fill("");
await page.waitForFunction(() => document.querySelectorAll("tbody tr").length === 3);
await page.getByRole("button", { name: /View/ }).first().click();
await page.getByRole("dialog", { name: "Sale receipt" }).waitFor();
await page.keyboard.press("Escape");
const pdf = await api("GET", `/api/pos/invoices/${all[0]._id}/pdf`);
ok(pdf.binary && pdf.binary.content_type === "application/pdf" && Buffer.from(pdf.binary.data_base64, "base64").subarray(0, 4).toString() === "%PDF", "PDF endpoint returns a real PDF");

console.log("reports");
await page.goto(`${FRONT}/dashboard/reports/sales/`);
const kpi = async (label) => num(await page.locator(`text=${label}`).first().locator("xpath=../..").innerText().then((t) => t.split("\n").pop()));
await page.getByText("Total Orders").waitFor();
await page.waitForFunction(() => document.body.innerText.includes("Sales Register") && document.querySelectorAll("tbody tr").length > 0);
const sr = await must("GET", "/api/reports/sales", null, { dateRange: "30days", section: "summary" });
eq(sr.metrics.totalRevenue, grand, "sales report revenue = sum of invoice totals");
eq(sr.metrics.totalOrders, 3, "sales report orders");
ok((await page.innerText("body")).replace(/,/g, "").includes(grand.toFixed(2)), "sales report page displays revenue");
// CSV export: rows = sale lines, parity with API
const [dl] = await Promise.all([page.waitForEvent("download"), page.getByRole("button", { name: /Export CSV/ }).click()]);
const csv = await readFile(await dl.path(), "utf8");
const csvRows = csv.replace(/^﻿/, "").trim().split(/\r?\n/);
eq(csvRows.length - 1, 4, "CSV has a row per sold line (header + 4)");
ok(csvRows[0].startsWith("Invoice No,Date,Product"), "CSV header");
const pl = await must("GET", "/api/reports/profit-loss", null, { dateRange: "30days" });
const salesLines = await must("GET", "/api/reports/sales", null, { dateRange: "30days", export: "true" });
ok(Math.abs(salesLines.table.data.reduce((s, r) => s + r.profit, 0) - pl.metrics.gross_profit) <= 0.02, "sum of sales-register profit = P&L gross profit (per-line rounding tolerance)");
await page.goto(`${FRONT}/dashboard/reports/profit-loss/`);
await page.getByText("Product Profitability").waitFor();
await page.waitForFunction(() => document.querySelectorAll("tbody tr").length > 0);
ok((await page.innerText("body")).replace(/,/g, "").includes(pl.metrics.gross_profit.toFixed(2)), "P&L page shows gross profit");
for (const p of ["inventory-value", "expiry", "fast-moving"]) {
  await page.goto(`${FRONT}/dashboard/reports/${p}/`);
  await page.waitForFunction(() => document.querySelectorAll("tbody tr").length > 0, null, { timeout: 15000 });
  ok(true, `${p} report renders rows`);
}
const fm = await must("GET", "/api/reports/fast-moving", null, { dateRange: "30days" });
eq(fm.table.data[0].product_name, "Paracetamol 500mg", "fast-moving ranks the best seller first");
eq(fm.table.data[0].qty_sold, 3 + 4 + 1, "fast-moving qty = units sold");
const inv = await must("GET", "/api/reports/inventory-value", null, {});
const inventoryValue = round2(((50 - 4 - 1) * 2) + (17 * 2) + (4 * 3));
eq(inv.metrics.purchase_value, inventoryValue, "inventory value = remaining stock x cost");

console.log("dashboard");
await page.goto(`${FRONT}/dashboard/`);
await page.getByText("Today's Sales").waitFor();
await page.waitForFunction(() => !document.body.innerText.includes("Applying Filters"));
const dash = await must("GET", "/api/dashboard", null, { dateRange: "today" });
eq(dash.metrics.todaySales, grand, "dashboard today's sales = invoice totals = sales report");
eq(dash.metrics.inventoryValue, inventoryValue, "dashboard inventory value = inventory report");
const dashText = (await page.innerText("body")).replace(/,/g, "");
ok(dashText.includes(grand.toFixed(2)), "dashboard card shows today's sales");
ok(dashText.includes(inventoryValue.toFixed(2)), "dashboard card shows inventory value");
await page.getByRole("button", { name: "Last 30 Days" }).click();
await page.getByRole("button", { name: /Apply Filter/ }).click();
await page.waitForFunction(() => document.querySelector("svg.recharts-surface") !== null);
ok(true, "dashboard charts render after changing the range");
eq(dash.paymentMethods.reduce((s, p) => s + p.revenue, 0) > 0, true, "payment breakdown has revenue");

console.log("audit logs");
await page.goto(`${FRONT}/dashboard/audit-logs/`);
await page.getByRole("combobox", { name: "Filter by action" }).selectOption("SALE");
await page.waitForFunction(() => document.querySelectorAll("tbody tr").length === 3);
ok(true, "action filter SALE shows the three sales");
await page.getByRole("button", { name: /Inspect/ }).first().click();
const modal = page.getByRole("dialog");
await modal.waitFor();
ok((await modal.innerText()).includes("State After Change"), "audit inspector shows the after state");
await modal.getByText("Full Raw JSON").click();
ok((await modal.innerText()).includes('"invoice_no"'), "raw JSON tab shows the payload");
ok(!(await modal.innerText()).includes("Tenant ID"), "no leftover tenant field");

ok(problems.length === 0, `no page errors or console warnings${problems.length ? ": " + problems.slice(0, 5).join(" | ") : ""}`);
await browser.close();
console.log(failures ? `\n${failures} FAILED` : "\nall passed");
process.exit(failures ? 1 : 0);
