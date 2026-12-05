// Backend hostile-input/e2e checks. Usage: node e2e/rust-core.mjs [port]  (devserver must be running on a fresh dir)
const port = process.argv[2] || '4101';
let token, fails = 0;
const api = async (method, path, body, query) => {
  const r = await fetch(`http://127.0.0.1:${port}/api_call`, { method: 'POST', body: JSON.stringify({ method, path, query, body, token }) });
  return r.json();
};
const check = (name, cond, extra) => { if (!cond) { fails++; console.log('FAIL', name, extra ?? ''); } else console.log('ok  ', name); };
await api('POST', '/api/auth/register', { name: 'Owner', email: 'o@x.com', password: 'password123' });
token = (await api('POST', '/api/auth/login', { email: 'o@x.com', password: 'password123' })).body.token;
const cat = (await api('POST', '/api/categories', { name: 'Tabs', description: 'd' })).body._id;
const mfr = (await api('POST', '/api/manufacturers', { name: 'Acme' })).body._id;
const mk = async (name, extra = {}) => (await api('POST', '/api/products', { name, category_id: cat, manufacturer_id: mfr, unit_of_measure: 'strip', ...extra })).body._id;
const p1 = await mk("Para%_'; DROP TABLE products;--");
const p2 = await mk('Ünïcode 薬 💊 name');
check('create products', p1 && p2);
let r = await api('GET', '/api/products', null, { q: "%_'", limit: '10' });
check('LIKE metachar search literal', r.body.total === 1, JSON.stringify(r.body).slice(0, 200));
r = await api('GET', '/api/products', null, { q: '薬', limit: '10' });
check('unicode search', r.body.total === 1);
r = await api('GET', '/api/products', null, { limit: '-5', offset: '99999999999999999999' });
check('weird paging no crash', r.status === 200, JSON.stringify(r));
const mkb = async (pid, n, extra = {}) => (await api('POST', '/api/inventory/batches', { product_id: pid, batch_number: n, qty_available: 10, selling_price: 10.05, cost_price: 4, expiry_date: '2999-01-01', ...extra }));
const b1 = (await mkb(p1, 'B1')).body._id;
check('dup batch number (case)', (await mkb(p1, 'b1')).status === 409);
check('NaN-ish qty string', (await mkb(p1, 'B2', { qty_available: 'abc' })).status === 400);
check('huge price rejected', (await mkb(p1, 'B3', { selling_price: 1e300 })).status === 400);
check('bad date rejected', (await mkb(p1, 'B4', { expiry_date: '2030-02-31' })).status === 400);
const sell = (items, extra = {}) => api('POST', '/api/pos/sell', { discount: 0, payment_method: 'CASH', items, ...extra });
const it = (q, d) => ({ product_id: p1, batch_id: b1, qty: q, ...(d === undefined ? {} : { discount: d }) });
check('qty 0', (await sell([it(0)])).status === 400);
check('qty negative', (await sell([it(-1)])).status === 400);
check('qty string', (await sell([it('1')])).status === 400);
check('discount>100 item', (await sell([it(1, 101)])).status === 400);
check('bill discount negative', (await sell([it(1)], { discount: -1 })).status === 400);
check('bill discount > subtotal', (await sell([it(1)], { discount: 1e308 })).status === 400);
check('oversell', (await sell([it(10), it(1)])).status === 400);
check('missing body', (await api('POST', '/api/pos/sell', null)).status === 400);
check('array body', (await api('POST', '/api/pos/sell', [])).status === 400);
// concurrent double-submit with same key
const key = 'idem-key-12345';
const rs = await Promise.all([1, 2, 3, 4, 5].map(() => sell([it(3)], { idempotency_key: key })));
const invs = new Set(rs.map(x => x.body.invoice_no));
check('concurrent idem single invoice', invs.size === 1 && rs.every(x => x.status === 200 || x.status === 201), JSON.stringify(rs.map(x => x.status)));
// concurrent different sales race for last stock (7 left)
const rs2 = await Promise.all([1, 2, 3, 4, 5].map(() => sell([it(3)])));
check('race: exactly 2 succeed', rs2.filter(x => x.status === 201).length === 2, JSON.stringify(rs2.map(x => x.status)));
const bl = (await api('GET', '/api/inventory/batches', null, { product_id: p1 })).body;
check('stock 1 left', bl[0].qty_available === 1, bl[0].qty_available);
// ledger consistency
const mv = (await api('GET', '/api/inventory/movements', null, { limit: '100' })).body.data;
const sum = mv.reduce((a, m) => a + m.quantity, 0);
check('ledger sums to qty_available', sum === 1, sum);
check('adjust below zero rejected', (await api('POST', '/api/inventory/adjust', { batch_id: b1, movement_type: 'DAMAGE', quantity: -2 })).status === 400);
check('adjust NaN string', (await api('POST', '/api/inventory/adjust', { batch_id: b1, movement_type: 'ADJUSTMENT', quantity: 'NaN' })).status === 400);
// invoices + pdf with non-ascii / long names
const list = (await api('GET', '/api/pos/invoices', null, { q: '%', limit: '5', page: '9223372036854775807' }));
check('invoice list huge page', list.status === 200 && list.body.invoices.length === 0, JSON.stringify(list).slice(0, 150));
check('invoice list q=%', (await api('GET', '/api/pos/invoices', null, { q: '%' })).body.total === 0);
const sid = rs.find(x => x.body.sale_id).body.sale_id;
const pdf = await api('GET', `/api/pos/invoices/${sid}/pdf`);
check('pdf ok', pdf.status === 200 && pdf.binary, JSON.stringify(pdf).slice(0, 100));
// many lines + unicode product
const b2 = (await mkb(p2, 'U1', { qty_available: 1000 })).body._id;
const many = Array.from({ length: 100 }, () => ({ product_id: p2, batch_id: b2, qty: 1, discount: 0 }));
const big = await sell(many);
check('100-line sale', big.status === 201, JSON.stringify(big).slice(0, 150));
check('101-line sale rejected', (await sell([...many, ...many.slice(0, 1)])).status === 400);
const pdf2 = await api('GET', `/api/pos/invoices/${big.body.sale_id}/pdf`);
check('pdf many lines unicode', pdf2.status === 200 && pdf2.binary);
// bulk
const rows = Array.from({ length: 1001 }, (_, i) => ({ name: 'Bulk ' + i, category_name: 'C1', manufacturer_name: 'M1', unit_of_measure: 'x' }));
check('bulk >1000 rejected', (await api('POST', '/api/products/bulk', rows)).status === 400);
r = await api('POST', '/api/products/bulk', [{ name: 'Okay one', category_name: 'Tabs', manufacturer_name: 'Acme', unit_of_measure: 'x', barcode: 'ZZ1' }, { name: 'Dup', category_name: 'Tabs', manufacturer_name: 'Acme', unit_of_measure: 'x', barcode: 'ZZ1' }]);
check('bulk dup barcode in file all-or-nothing', r.status === 400 && (await api('GET', '/api/products', null, { q: 'Okay' })).body.length === 0);
r = await api('POST', '/api/products/bulk', Array.from({ length: 1000 }, (_, i) => ({ name: 'Bulk ' + i, category_name: 'C1', manufacturer_name: 'M1', unit_of_measure: 'x', barcode: 'BC' + i })));
check('bulk 1000 ok', r.status === 201 && r.body.count === 1000, JSON.stringify(r).slice(0, 150));
check('long field rejected', (await api('POST', '/api/products', { name: 'Longy', category_id: cat, manufacturer_id: mfr, unit_of_measure: 'x', brand: 'a'.repeat(5000) })).status === 400);
check('huge name rejected', (await api('POST', '/api/categories', { name: 'a'.repeat(100000) })).status === 400);
check('category desc kept', (await api('PUT', `/api/categories/${cat}`, { name: 'Tabs' })).status === 200 && (await api('GET', '/api/categories')).body[0].description === 'd');
console.log(fails ? `${fails} FAILED` : 'ALL PASSED');
process.exit(fails ? 1 : 0);
