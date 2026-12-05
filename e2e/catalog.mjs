// End-to-end checks for the catalog area: products, categories, manufacturers, inventory, customers, suppliers.
// Needs: devserver on BACKEND (fresh data dir recommended) and `next dev` on UI.
//   MEDIPOS_DEV_PORT=4105 MEDIPOS_DEV_DIR=/tmp/medipos-ui-catalog /tmp/ui-catalog-devserver &
//   node e2e/catalog.mjs
import { chromium } from "playwright";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const BACKEND = process.env.BACKEND || "http://127.0.0.1:4105";
const UI = process.env.UI || "http://localhost:3100";
const EMAIL = "o@x.com";
const PASSWORD = "Passw0rd!x1";

let failures = 0;
const check = (name, cond, extra = "") => {
  if (cond) console.log(`  ok   ${name}`);
  else {
    failures++;
    console.log(`  FAIL ${name} ${extra}`);
  }
};
const section = (s) => console.log(`\n== ${s}`);

let token = null;
async function api(method, p, body, query) {
  const r = await fetch(`${BACKEND}/api_call`, {
    method: "POST",
    body: JSON.stringify({ method, path: p, query: query || {}, body: body ?? null, token }),
  });
  return r.json();
}

async function setup() {
  let r = await api("POST", "/api/auth/login", { email: EMAIL, password: PASSWORD });
  if (r.status !== 200) {
    await api("POST", "/api/auth/register", { name: "Owner", email: EMAIL, password: PASSWORD });
    r = await api("POST", "/api/auth/login", { email: EMAIL, password: PASSWORD });
    token = r.body.token;
    await api("POST", "/api/onboarding", { business_name: "Test Pharmacy" });
    await api("PUT", "/api/onboarding", { step: "business-details", data: { country: "India", currency: "INR", timezone: "Asia/Kolkata" } });
    r = await api("POST", "/api/auth/login", { email: EMAIL, password: PASSWORD });
  }
  token = r.body.token;
}

const OID_MISSING = "0123456789abcdef01234567";

async function main() {
  await setup();
  const stamp = Date.now().toString(36);
  const existing = await api("GET", "/api/products", null, { limit: "1" });
  if (existing.body.total > 0) throw new Error("Backend data dir is not fresh (list assertions assume only seeded data). Wipe MEDIPOS_DEV_DIR and restart the devserver.");

  // ---------------------------------------------------------------- seed through the API
  const cat = (await api("POST", "/api/categories", { name: `Antibiotics ${stamp}` })).body._id;
  const mfr = (await api("POST", "/api/manufacturers", { name: `Cipla ${stamp}` })).body._id;
  const mk = (name, extra = {}) => ({ name, category_id: cat, manufacturer_id: mfr, unit_of_measure: "Tablet", ...extra });
  const bigPrefix = `Bulkseed${stamp}`;
  // 130 products so the 100-row first page needs a second page
  for (let i = 1; i <= 130; i++) {
    const r = await api("POST", "/api/products", mk(`${bigPrefix} ${String(i).padStart(3, "0")}`));
    if (r.status !== 201) throw new Error("seed failed " + JSON.stringify(r));
  }
  const lowName = `Lowstock ${stamp}`;
  const lowP = (await api("POST", "/api/products", mk(lowName, { minimum_stock: 50, strength: "250mg" }))).body._id;
  const stripName = `Stripunit ${stamp}`;
  // unit not in the form's dropdown (as a bulk-uploaded product could have)
  const stripP = (await api("POST", "/api/products", mk(stripName, { unit_of_measure: "Strip", dosage_form: "Lozenge", barcode: `BC${stamp}` }))).body._id;
  const supplierName = `Supplier ${stamp}`;
  const supplierId = (await api("POST", "/api/suppliers", { name: supplierName, phone: "555-0101" })).body._id;
  // customer with only a name: phone/email/address/notes/date_of_birth come back as null
  const nullCust = (await api("POST", "/api/customers", { name: `Nullfields ${stamp}` })).body._id;

  const browser = await chromium.launch();
  const context = await browser.newContext({ viewport: { width: 1400, height: 900 } });
  await context.addInitScript(
    ([b, t]) => {
      localStorage.setItem("mpos_dev_backend", b);
      localStorage.setItem("mpos_session_token", t);
    },
    [BACKEND, token]
  );
  const page = await context.newPage();
  page.setDefaultTimeout(30000);
  const pageErrors = [];
  page.on("pageerror", (e) => pageErrors.push(String(e)));
  page.on("console", (m) => {
    if (m.type() === "error" || (m.type() === "warning" && /React|key|hydrat|act\(/i.test(m.text()))) {
      const t = m.text();
      // Expected: a deliberate 4xx from the API is logged by the app's own console.error
      if (!/Failed to load resource|Bulk upload failed/.test(t)) pageErrors.push(`console.${m.type()}: ${t}`);
    }
  });
  const go = async (p) => {
    await page.goto(UI + p, { waitUntil: "domcontentloaded" });
  };
  const bodyText = async () => (await page.locator("body").innerText()).replace(/\s+/g, " ");

  // ---------------------------------------------------------------- products list
  section("products list: infinite scroll, search, no duplicates");
  await go("/dashboard/products/");
  await page.waitForSelector(`text=${bigPrefix} 001`);
  let rows = await page.locator("tbody tr").count();
  check("first page shows 100 rows", rows === 100, `got ${rows}`);
  await page.getByRole("button", { name: /Load more/ }).click();
  await page.waitForFunction((n) => document.querySelectorAll("tbody tr").length >= n, 132);
  rows = await page.locator("tbody tr").count();
  check("second page appended (no duplicates, 132 total)", rows === 132, `got ${rows}`);
  const names = await page.locator("tbody tr td:first-child a").allInnerTexts();
  check("no duplicate rows", new Set(names).size === names.length);
  check("footer says showing all", /Showing all 132 products/.test(await bodyText()), await bodyText().then((t) => t.slice(-200)));

  // typing fast: results must match the final query only
  const search = page.getByLabel("Search products");
  await search.click();
  await page.keyboard.type(`${bigPrefix} 12`, { delay: 5 });
  await page.waitForFunction(() => document.querySelectorAll("tbody tr").length === 12, null, { timeout: 8000 }).catch(() => {});
  await page.waitForTimeout(600);
  rows = await page.locator("tbody tr").count();
  check("fast typing -> 12 matches for '12'", rows === 12, `got ${rows}`); // 012, 112, 120..129
  await search.fill(`zzzz-no-such-${stamp}`);
  await page.waitForSelector("text=No products found");
  check("empty state for no match", true);
  check("empty state has no add button while searching", (await page.getByText("Add Your First Product").count()) === 0);
  await search.fill("");
  await page.waitForSelector(`text=${bigPrefix} 001`);
  rows = await page.locator("tbody tr").count();
  check("clearing search resets to first page of 100", rows === 100, `got ${rows}`);
  // multi-word search + barcode search
  await search.fill(`low ${stamp}`);
  await page.waitForSelector(`text=${lowName}`);
  check("multi-token search finds product", (await page.locator("tbody tr").count()) === 1);
  await search.fill(`BC${stamp}`);
  await page.waitForSelector(`text=${stripName}`);
  check("barcode search", true);

  // ---------------------------------------------------------------- product view/edit id handling
  section("product view/edit id handling");
  for (const [label, p] of [
    ["view missing id", "/dashboard/products/view/"],
    ["edit missing id", "/dashboard/products/edit/"],
    ["view malformed id", "/dashboard/products/view/?id=abc"],
    ["edit malformed id", "/dashboard/products/edit/?id=abc"],
    ["view unknown id", `/dashboard/products/view/?id=${OID_MISSING}`],
    ["edit unknown id", `/dashboard/products/edit/?id=${OID_MISSING}`],
  ]) {
    await go(p);
    const ok = await page
      .waitForSelector("text=/not found|Invalid Product ID|Return to Products/i", { timeout: 8000 })
      .then(() => true)
      .catch(() => false);
    check(`${label}: shows an error + way back`, ok);
  }
  await go(`/dashboard/products/view/?id=${stripP}`);
  await page.waitForSelector(`h2:has-text("${stripName}")`);
  check("view page shows product", /Strip/.test(await bodyText()));
  check("view: Receive Stock link carries product id", (await page.getByRole("main").getByRole("link", { name: "Receive Stock" }).getAttribute("href")).includes(stripP));

  // edit a product whose dropdown values are not in the form's option lists
  await go(`/dashboard/products/edit/?id=${stripP}`);
  await page.waitForSelector("#name");
  await page.waitForFunction(() => document.querySelector("#category_id")?.value);
  check("edit: unit_of_measure outside the option list is preserved", (await page.locator("#unit_of_measure").inputValue()) === "Strip", await page.locator("#unit_of_measure").inputValue());
  check("edit: dosage_form outside the option list is preserved", (await page.locator("#dosage_form").inputValue()) === "Lozenge");
  await page.fill("#rack_number", "R9");
  await page.getByRole("button", { name: "Update Product" }).click();
  await page.waitForURL(/\/dashboard\/products\/?$/);
  const afterEdit = await api("GET", `/api/products/${stripP}`);
  check("edit saved without clobbering unit/dosage", afterEdit.body.rack_number === "R9" && afterEdit.body.unit_of_measure === "Strip" && afterEdit.body.dosage_form === "Lozenge", JSON.stringify(afterEdit.body));

  // edit history shows what changed
  await go(`/dashboard/products/edit/?id=${stripP}`);
  await page.waitForSelector("text=Edit History");
  check("edit history lists the changed field", /rack number/i.test(await bodyText()), (await bodyText()).slice(-400));

  // ---------------------------------------------------------------- product add form
  section("product add: validation, duplicate barcode, double submit");
  await go("/dashboard/products/add/");
  await page.waitForSelector("#name");
  await page.waitForFunction(() => document.querySelectorAll("#category_id option").length > 1);
  await page.getByRole("button", { name: "Save Product" }).click();
  await page.waitForSelector("text=Please fix the highlighted fields");
  const t0 = await bodyText();
  check("empty submit shows field messages", /Medicine Name is required/.test(t0) && /Please select a valid Category/.test(t0) && /Unit of Measure is required/.test(t0));
  const newName = `Added ${stamp}`;
  await page.fill("#name", newName);
  await page.selectOption("#category_id", cat);
  await page.selectOption("#manufacturer_id", mfr);
  await page.selectOption("#unit_of_measure", "Tablet");
  await page.fill("#barcode", `BC${stamp}`); // taken by stripP
  await page.getByRole("button", { name: "Save Product" }).click();
  await page.waitForSelector("text=A product with this barcode already exists");
  check("duplicate barcode error displayed, still on form", /products\/add/.test(page.url()));
  await page.fill("#barcode", `NEW${stamp}`);
  await page.fill("#minimum_stock", "-3");
  await page.getByRole("button", { name: "Save Product" }).click();
  await page.waitForSelector("text=/Too small|greater than or equal/i");
  check("negative minimum stock rejected with a message", true);
  await page.fill("#minimum_stock", "5");
  const saveBtn = page.getByRole("button", { name: /Save Product/ });
  await saveBtn.dblclick();
  await page.waitForURL(/\/dashboard\/products\/?$/);
  await page.waitForTimeout(500);
  const dup = await api("GET", "/api/products", null, { q: newName, limit: "50" });
  check("double-click creates exactly one product", dup.body.total === 1, `total=${dup.body.total}`);

  // ---------------------------------------------------------------- categories / manufacturers
  section("categories & manufacturers");
  for (const [kind, label, extraField] of [
    ["categories", "Category", "description"],
    ["manufacturers", "Manufacturer", "contact_info"],
  ]) {
    await go(`/dashboard/products/${kind}/`);
    await page.getByRole("button", { name: `Add ${label}` }).click();
    await page.getByRole("button", { name: `Save ${label}` }).click();
    await page.waitForSelector("text=/is required/");
    check(`${kind}: empty name shows validation`, true);
    const nm = `UI ${label} ${stamp}`;
    await page.getByLabel("Name *").fill(nm);
    await page.getByRole("button", { name: `Save ${label}` }).click();
    await page.waitForSelector(`td:has-text("${nm}")`);
    check(`${kind}: created and listed`, true);
    // duplicate
    await page.getByRole("button", { name: `Add ${label}` }).click();
    await page.getByLabel("Name *").fill(nm.toLowerCase());
    await page.getByRole("button", { name: `Save ${label}` }).click();
    await page.waitForSelector(`text=${label} already exists`);
    check(`${kind}: duplicate (case-insensitive) rejected with message in the dialog`, true);
    await page.getByRole("button", { name: "Cancel" }).click();
    // edit
    const row = page.locator("tr", { hasText: nm });
    await row.getByRole("button", { name: `Edit ${label}` }).click();
    await page.getByLabel("Name *").fill(nm + " v2");
    await page.locator(`#${label.toLowerCase()}-${extraField}`).fill("extra info");
    await page.getByRole("button", { name: `Update ${label}` }).click();
    await page.waitForSelector(`td:has-text("${nm} v2")`);
    check(`${kind}: edit persisted in list`, /extra info/.test(await bodyText()));
  }

  // ---------------------------------------------------------------- bulk upload
  section("bulk CSV upload");
  await go("/dashboard/products/add/");
  await page.getByRole("button", { name: "Bulk Upload CSV" }).click();
  const [dl] = await Promise.all([page.waitForEvent("download"), page.getByRole("button", { name: "Download Template CSV" }).click()]);
  const tpl = fs.readFileSync(await dl.path(), "utf8");
  check("template has header + one example row", tpl.trim().split(/\r?\n/).length === 2 && tpl.startsWith("name,category_name,manufacturer_name,unit_of_measure"));
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "uicat-"));
  const writeCsv = (name, text) => {
    const f = path.join(tmp, name);
    fs.writeFileSync(f, text);
    return f;
  };
  const input = page.locator('input[type="file"]');
  // wrong columns
  await input.setInputFiles(writeCsv("cols.csv", "foo,bar\n1,2\n"));
  await page.getByRole("button", { name: "Upload Data" }).click();
  await page.waitForSelector("text=Missing required columns");
  check("missing columns reported", true);
  // not a csv
  await input.setInputFiles(writeCsv("x.txt", "hello"));
  await page.waitForSelector("text=valid CSV file");
  check("non-CSV rejected", true);
  // bad rows are all reported, nothing saved
  const hdr = "name,category_name,manufacturer_name,unit_of_measure,barcode,tax_rate";
  const bad = [hdr, `Good A${stamp},CatX${stamp},MfrX${stamp},Tablet,,`, `B${stamp},CatX${stamp},MfrX${stamp},Tablet,BC${stamp},`, `C${stamp},CatX${stamp},MfrX${stamp},Tablet,,abc`, `,,,,,`, `D${stamp},,MfrX${stamp},Tablet,,`].join("\n");
  await input.setInputFiles(writeCsv("bad.csv", bad));
  await page.getByRole("button", { name: "Upload Data" }).click();
  await page.waitForSelector("text=Errors found in upload");
  let txt = await bodyText();
  check("existing barcode row reported with row number", /Row 3: Barcode 'BC\w+' already exists/.test(txt), txt.slice(-500));
  check("non-numeric tax_rate reported", /Row 4 \[tax_rate\]/.test(txt));
  check("fully blank row is skipped, not reported as an error", !/Row 6/.test(txt), txt.slice(-500));
  check("missing category reported", /Row 5: category_name and manufacturer_name are required|Row 6: category_name/.test(txt));
  const nothing = await api("GET", "/api/products", null, { q: `Good A${stamp}`, limit: "5" });
  check("nothing saved when any row is invalid", nothing.body.total === 0);
  // good upload
  const good = [hdr, `Bulk One ${stamp},CatX${stamp},MfrX${stamp},Strip,,5`, `Bulk Two ${stamp},catx${stamp},MfrX${stamp},Box,,0`].join("\n");
  await input.setInputFiles(writeCsv("good.csv", good));
  await page.getByRole("button", { name: "Upload Data" }).click();
  await page.waitForSelector("text=Upload Complete");
  await page.waitForURL(/\/dashboard\/products\/?$/, { timeout: 10000 });
  const bulk = await api("GET", "/api/products", null, { q: `Bulk One ${stamp}`, limit: "5" });
  check("bulk products created", bulk.body.total === 1);
  const cats = await api("GET", "/api/categories");
  check("category created once, reused case-insensitively", cats.body.filter((c) => c.name.toLowerCase() === `catx${stamp}`).length === 1);
  // a bulk product with unit "Box" must be editable (dropdown does not know it)
  const boxId = (await api("GET", "/api/products", null, { q: `Bulk Two ${stamp}`, limit: "5" })).body.items[0]._id;
  await go(`/dashboard/products/edit/?id=${boxId}`);
  await page.waitForFunction(() => document.querySelector("#category_id")?.value);
  await page.getByRole("button", { name: "Update Product" }).click();
  await page.waitForURL(/\/dashboard\/products\/?$/, { timeout: 10000 }).catch(() => {});
  check("bulk-uploaded product (unit 'Box') can be re-saved from the edit form", /\/dashboard\/products\/?$/.test(page.url()), (await bodyText()).slice(0, 300));

  // ---------------------------------------------------------------- inventory: receive stock
  section("add stock / stock list / adjust / alerts");
  await go(`/dashboard/inventory/add-stock/?product_id=${lowP}`);
  await page.waitForSelector("text=Receive New Stock");
  await page.waitForFunction((n) => document.body.innerText.includes(n), lowName);
  check("add-stock preselects product from ?product_id", true);
  await page.getByRole("button", { name: "Add Stock" }).click();
  await page.waitForSelector("text=/Batch number is required/");
  const tt = await bodyText();
  check("validation: batch number, quantity, selling price", /Quantity received must be greater than zero/.test(tt) && /Selling price must be greater than zero/.test(tt));
  const todayStr = new Date().toISOString().slice(0, 10);
  const fill = async (label, v) => page.getByLabel(label).fill(String(v));
  await fill("Batch Number *", `B1-${stamp}`);
  await fill("Quantity Received *", 20);
  await fill("Cost Price", 10);
  await fill("Selling Price *", 15);
  await page.getByLabel("Supplier").click().catch(() => {});
  await page.keyboard.press("Escape");
  // past expiry
  await page.getByLabel("Expiry Date").evaluate((el) => el.removeAttribute("min"));
  await fill("Expiry Date", "2020-01-01");
  await page.getByRole("button", { name: "Add Stock" }).click();
  await page.waitForSelector("text=Expiry date is in the past");
  check("past expiry rejected with message", true);
  await fill("Expiry Date", "2099-12-31");
  await page.getByRole("button", { name: "Add Stock" }).dblclick();
  await page.waitForURL(/stock-list/);
  const bl = await api("GET", "/api/inventory/batches", null, { product_id: lowP });
  check("double-click receives exactly one batch", bl.body.length === 1, `got ${bl.body.length}`);
  check("batch stored qty 20", bl.body[0].qty_available === 20);
  // duplicate batch number
  await go(`/dashboard/inventory/add-stock/?product_id=${lowP}`);
  await page.waitForFunction((n) => document.body.innerText.includes(n), lowName);
  await fill("Batch Number *", `b1-${stamp}`);
  await fill("Quantity Received *", 5);
  await fill("Selling Price *", 15);
  await page.getByRole("button", { name: "Add Stock" }).click();
  await page.waitForSelector("text=This batch number already exists for this product");
  check("duplicate batch number error displayed", true);
  // expired batch via API is impossible; second valid batch with supplier
  const b2 = await api("POST", "/api/inventory/batches", { product_id: lowP, batch_number: `B2-${stamp}`, qty_available: 3, cost_price: 1, selling_price: 2, supplier: supplierId, expiry_date: "2099-01-01" });
  check("API batch with supplier id", b2.status === 201, JSON.stringify(b2));

  // stock list tree
  await go("/dashboard/inventory/stock-list/");
  await page.waitForSelector(`text=${lowName}`);
  const grp = page.locator("[role=button][aria-expanded]", { hasText: lowName });
  check("group row shows 2 batches and total 23", /2 batches/.test(await grp.innerText()) && /23/.test(await grp.innerText()), await grp.innerText());
  check("low-stock badge (23 <= min 50)", /Low Stock/.test(await grp.innerText()));
  await grp.click();
  await page.waitForSelector(`text=B1-${stamp}`);
  const t3 = await bodyText();
  check("batch rows show supplier name, expiry and currency", t3.includes(supplierName) && t3.includes("2099-12-31") && /₹\s?10\.00/.test(t3), t3.slice(-600));
  await grp.focus();
  await page.keyboard.press("Enter");
  await page.waitForSelector(`text=B1-${stamp}`, { state: "detached" });
  check("keyboard Enter collapses the group", true);
  await page.getByPlaceholder(/Search product, strength/).fill(`B2-${stamp}`);
  await page.waitForTimeout(200);
  check("search by batch number finds the group", (await page.locator("[role=button][aria-expanded]").count()) === 1);
  await page.getByRole("button", { name: "Reset" }).click();

  // adjust
  await go("/dashboard/inventory/adjust-stock/");
  await page.waitForFunction(() => document.querySelectorAll("#adjust-batch option").length > 1);
  const b1id = bl.body[0]._id;
  await page.selectOption("#adjust-batch", b1id);
  await page.fill("#adjust-qty", "5"); // DAMAGE default -> must be negative
  await page.getByRole("button", { name: "Confirm Adjustment" }).click();
  await page.waitForSelector("text=Damage must reduce stock");
  check("damage with positive qty rejected", true);
  await page.fill("#adjust-qty", "-100");
  await page.getByRole("button", { name: "Confirm Adjustment" }).click();
  await page.waitForSelector("text=insufficient stock");
  check("over-deduction rejected with server message", true);
  await page.fill("#adjust-qty", "-5");
  await page.fill("#adjust-notes", "broken in transit");
  await page.getByRole("button", { name: "Confirm Adjustment" }).dblclick();
  await page.waitForURL(/stock-list/);
  const after = await api("GET", "/api/inventory/batches", null, { product_id: lowP });
  check("one adjustment of -5 applied (20 -> 15)", after.body.find((b) => b._id === b1id).qty_available === 15, JSON.stringify(after.body.map((b) => b.qty_available)));

  // history
  await go("/dashboard/inventory/history/");
  await page.waitForSelector("text=broken in transit");
  const ht = await bodyText();
  check("history shows purchase + damage with ledger", /PURCHASE/.test(ht) && /DAMAGE/.test(ht) && /-5/.test(ht));
  await page.getByPlaceholder(/Search product, batch number/).fill("broken");
  await page.waitForFunction(() => document.querySelectorAll("tbody tr").length === 1);
  check("history search narrows to one row", true);

  // low stock alerts
  await go("/dashboard/inventory/alerts/");
  await page.getByLabel("Search alerts").fill(lowName);
  await page.waitForSelector(`text=${lowName}`);
  const arow = page.locator("tr", { hasText: lowName });
  check("alert row shows shortfall 32 (min 50, stock 18)", /32/.test(await arow.innerText()), await arow.innerText());
  check("reorder link carries product id", (await arow.getByRole("link", { name: "Reorder" }).getAttribute("href")).includes(lowP));

  // ---------------------------------------------------------------- customers
  section("customers");
  await go(`/dashboard/customers/edit/?id=${nullCust}`);
  await page.waitForSelector("#customer-name");
  await page.waitForFunction(() => document.querySelector("#customer-name").value);
  await page.fill("#customer-phone", "999-111");
  await page.getByRole("button", { name: "Update Customer" }).click();
  await page.locator(".swal2-confirm").click(); // success dialog
  await page.waitForURL(/customers\/view/, { timeout: 8000 }).catch(() => {});
  check("customer with null optional fields can be edited and saved", /customers\/view/.test(page.url()), (await bodyText()).slice(0, 300));
  await page.waitForSelector("text=999-111");
  // dismiss sweetalert if present
  await go("/dashboard/customers/add/");
  await page.getByRole("button", { name: "Save Customer" }).click();
  await page.waitForSelector("text=Customer name is required");
  await page.fill("#customer-name", `Cust ${stamp}`);
  await page.fill("#customer-email", "not-an-email");
  await page.getByRole("button", { name: "Save Customer" }).click();
  await page.waitForSelector("text=/valid email|Invalid email/i");
  check("customer: bad email blocked", true);
  await page.fill("#customer-email", `c${stamp}@x.com`);
  await page.getByRole("button", { name: "Save Customer" }).dblclick();
  await page.waitForURL(/\/dashboard\/customers\/?$/);
  await page.waitForTimeout(500);
  const cl = await api("GET", "/api/customers", null, { q: `Cust ${stamp}` });
  check("customer double-click creates one", cl.body.total === 1, `total=${cl.body.total}`);
  await page.getByLabel(/Search customers/).fill(`Cust ${stamp}`);
  await page.waitForFunction(() => document.querySelectorAll("tbody tr").length === 1);
  check("customer search narrows list", true);
  await page.getByLabel(/Search customers/).fill("");
  for (const [label, p] of [
    ["customer view missing id", "/dashboard/customers/view/"],
    ["customer edit missing id", "/dashboard/customers/edit/"],
    ["customer view bad id", "/dashboard/customers/view/?id=zz"],
    ["customer view unknown id", `/dashboard/customers/view/?id=${OID_MISSING}`],
  ]) {
    await go(p);
    const ok = await page.waitForSelector("text=/not found|Invalid customer|Return to Customers|Failed to load/i", { timeout: 8000 }).then(() => true).catch(() => false);
    check(`${label}: shows an error`, ok);
  }

  // ---------------------------------------------------------------- suppliers
  section("suppliers");
  await go("/dashboard/suppliers/add/");
  await page.fill("#supplier-name", "x");
  await page.getByRole("button", { name: "Save Supplier" }).click();
  await page.waitForSelector("text=Supplier name is required");
  check("supplier: short name -> server validation message shown", true);
  await page.fill("#supplier-name", supplierName.toUpperCase());
  await page.getByRole("button", { name: "Save Supplier" }).click();
  await page.waitForSelector("text=already exists");
  check("supplier: duplicate name (case-insensitive) rejected", true);
  const sname = `Sup2 ${stamp}`;
  await page.fill("#supplier-name", sname);
  await page.fill("#supplier-email", `s${stamp}@x.com`);
  await page.getByRole("button", { name: "Save Supplier" }).dblclick();
  await page.waitForURL(/\/dashboard\/suppliers\/?$/);
  await page.waitForSelector(`text=${sname}`);
  const sl = await api("GET", "/api/suppliers");
  check("supplier double-click creates one", sl.body.filter((s) => s.name === sname).length === 1);
  await page.getByLabel(/Search suppliers/).fill("555-0101");
  await page.waitForFunction(() => document.querySelectorAll("tbody tr").length === 1);
  check("supplier search by phone", true);
  for (const [label, p] of [
    ["supplier view missing id", "/dashboard/suppliers/view/"],
    ["supplier edit missing id", "/dashboard/suppliers/edit/"],
    ["supplier view unknown id", `/dashboard/suppliers/view/?id=${OID_MISSING}`],
    ["supplier edit unknown id", `/dashboard/suppliers/edit/?id=${OID_MISSING}`],
  ]) {
    await go(p);
    const ok = await page.waitForSelector("text=/not found|Invalid supplier|Return to Suppliers|Failed to fetch/i", { timeout: 8000 }).then(() => true).catch(() => false);
    check(`${label}: shows an error`, ok);
  }
  // rename propagates to batches and purchase history
  await go(`/dashboard/suppliers/edit/?id=${supplierId}`);
  await page.waitForFunction(() => document.querySelector("#supplier-name")?.value);
  await page.fill("#supplier-name", supplierName + " Renamed");
  await page.getByRole("button", { name: "Save Changes" }).click();
  await page.waitForURL(/\/dashboard\/suppliers\/?$/);
  await go(`/dashboard/suppliers/purchase-history/?supplierId=${supplierId}`);
  await page.waitForSelector(`text=B2-${stamp}`);
  check("purchase history lists the batch after rename", /Renamed/.test(await bodyText()));
  check("purchase history shows cost in store currency", /₹/.test(await bodyText()));

  // ---------------------------------------------------------------- runtime errors
  section("runtime errors");
  check("no uncaught page errors / React warnings", pageErrors.length === 0, "\n    " + pageErrors.slice(0, 8).join("\n    "));

  await browser.close();
  console.log(failures ? `\n${failures} check(s) FAILED` : "\nall checks passed");
  process.exit(failures ? 1 : 0);
}

main().catch((e) => {
  console.error(e);
  process.exit(2);
});
