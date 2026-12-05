-- MediPOS local schema. Single store per install (no tenant column).
-- Conventions: ids are 24-char hex strings (ObjectId look-alikes) emitted as `_id`;
-- timestamps are ISO-8601 UTC text; money is REAL rounded to 2dp (see util::round2);
-- booleans are INTEGER 0/1; JSON blobs are TEXT.

CREATE TABLE store (
  id            TEXT PRIMARY KEY CHECK (id = 'local'),
  business_name TEXT,
  country       TEXT,
  currency      TEXT,
  timezone      TEXT,
  status        TEXT NOT NULL DEFAULT 'PENDING',  -- PENDING until onboarding finishes, then ACTIVE
  created_at    TEXT NOT NULL,
  updated_at    TEXT
);

CREATE TABLE app_meta (key TEXT PRIMARY KEY, value TEXT);

CREATE TABLE roles (
  _id         TEXT PRIMARY KEY,
  name        TEXT NOT NULL,
  description TEXT,
  permissions TEXT NOT NULL DEFAULT '[]',          -- JSON [{module, action}]
  created_at  TEXT NOT NULL,
  updated_at  TEXT
);
CREATE UNIQUE INDEX idx_roles_name ON roles (name COLLATE NOCASE);

CREATE TABLE users (
  _id                 TEXT PRIMARY KEY,
  name                TEXT NOT NULL,
  email               TEXT NOT NULL UNIQUE,
  password_hash       TEXT NOT NULL,
  role                TEXT NOT NULL,               -- OWNER | CUSTOM (| legacy MANAGER/PHARMACIST/CASHIER)
  role_id             TEXT REFERENCES roles(_id),
  phone               TEXT,
  job_title           TEXT,
  language_preference TEXT,
  timezone            TEXT,
  profile_image       TEXT,
  password_changed_at TEXT,
  created_at          TEXT NOT NULL,
  updated_at          TEXT
);

CREATE TABLE sessions (
  token      TEXT PRIMARY KEY,
  user_id    TEXT NOT NULL REFERENCES users(_id) ON DELETE CASCADE,
  created_at TEXT NOT NULL,
  last_seen  TEXT NOT NULL
);
CREATE INDEX idx_sessions_user ON sessions (user_id);

CREATE TABLE categories (
  _id         TEXT PRIMARY KEY,
  name        TEXT NOT NULL,
  description TEXT,
  created_at  TEXT NOT NULL,
  updated_at  TEXT
);
CREATE UNIQUE INDEX idx_categories_name ON categories (name COLLATE NOCASE);

CREATE TABLE manufacturers (
  _id          TEXT PRIMARY KEY,
  name         TEXT NOT NULL,
  contact_info TEXT,
  created_at   TEXT NOT NULL,
  updated_at   TEXT
);
CREATE UNIQUE INDEX idx_manufacturers_name ON manufacturers (name COLLATE NOCASE);

CREATE TABLE products (
  _id                     TEXT PRIMARY KEY,
  name                    TEXT NOT NULL,
  generic_name            TEXT,
  brand                   TEXT,
  barcode                 TEXT,
  sku                     TEXT,
  category_id             TEXT NOT NULL REFERENCES categories(_id),
  manufacturer_id         TEXT NOT NULL REFERENCES manufacturers(_id),
  schedule_class          TEXT,
  hsn_code                TEXT,
  ndc_code                TEXT,
  strength                TEXT,
  dosage_form             TEXT,
  route_of_administration TEXT,
  active_ingredients      TEXT,
  storage_conditions      TEXT,
  pregnancy_category      TEXT,
  requires_prescription   INTEGER NOT NULL DEFAULT 0,
  unit_of_measure         TEXT NOT NULL,
  package_type            TEXT,
  package_size            REAL NOT NULL DEFAULT 1,
  rack_number             TEXT,
  minimum_stock           REAL NOT NULL DEFAULT 0,
  tax_rate                REAL NOT NULL DEFAULT 0,
  status                  TEXT NOT NULL DEFAULT 'ACTIVE',
  created_at              TEXT NOT NULL,
  updated_at              TEXT
);
CREATE UNIQUE INDEX idx_products_barcode ON products (barcode) WHERE barcode IS NOT NULL AND barcode <> '';
CREATE INDEX idx_products_name ON products (name COLLATE NOCASE);
CREATE INDEX idx_products_category ON products (category_id);
CREATE INDEX idx_products_manufacturer ON products (manufacturer_id);

CREATE TABLE suppliers (
  _id        TEXT PRIMARY KEY,
  name       TEXT NOT NULL,
  phone      TEXT,
  email      TEXT,
  address    TEXT,
  created_at TEXT NOT NULL,
  updated_at TEXT
);

CREATE TABLE customers (
  _id                 TEXT PRIMARY KEY,
  customer_id         TEXT NOT NULL,              -- human-facing id, unique
  name                TEXT NOT NULL,
  phone               TEXT,
  email               TEXT,
  address             TEXT,
  notes               TEXT,
  date_of_birth       TEXT,
  status              TEXT NOT NULL DEFAULT 'ACTIVE',
  lifetime_spending   REAL NOT NULL DEFAULT 0,
  outstanding_balance REAL NOT NULL DEFAULT 0,
  store_credit        REAL NOT NULL DEFAULT 0,
  loyalty_points      REAL NOT NULL DEFAULT 0,
  last_visit          TEXT,
  created_at          TEXT NOT NULL,
  updated_at          TEXT
);
CREATE UNIQUE INDEX idx_customers_customer_id ON customers (customer_id);
CREATE INDEX idx_customers_name ON customers (name COLLATE NOCASE);

CREATE TABLE batches (
  _id           TEXT PRIMARY KEY,
  product_id    TEXT NOT NULL REFERENCES products(_id),
  batch_number  TEXT NOT NULL,
  supplier      TEXT,                              -- free-text supplier name, as in the original app
  qty_available REAL NOT NULL DEFAULT 0 CHECK (qty_available >= 0),
  cost_price    REAL NOT NULL DEFAULT 0,
  selling_price REAL NOT NULL DEFAULT 0,
  expiry_date   TEXT,                              -- yyyy-MM-dd or NULL (never expires)
  created_at    TEXT NOT NULL,
  updated_at    TEXT
);
CREATE INDEX idx_batches_product ON batches (product_id);
CREATE INDEX idx_batches_expiry ON batches (expiry_date);

CREATE TABLE stock_movements (
  _id           TEXT PRIMARY KEY,
  product_id    TEXT NOT NULL,
  batch_id      TEXT NOT NULL,
  movement_type TEXT NOT NULL,                     -- PURCHASE | SALE | DAMAGE | RETURN | ADJUSTMENT
  quantity      REAL NOT NULL,
  before_qty    REAL NOT NULL,
  after_qty     REAL NOT NULL,
  notes         TEXT,
  created_by    TEXT,
  created_at    TEXT NOT NULL
);
CREATE INDEX idx_movements_product ON stock_movements (product_id, created_at);
CREATE INDEX idx_movements_batch ON stock_movements (batch_id);
CREATE INDEX idx_movements_created ON stock_movements (created_at);

CREATE TABLE sales (
  _id                     TEXT PRIMARY KEY,
  invoice_no              TEXT NOT NULL UNIQUE,    -- INV-<year>-<0001>
  customer_id             TEXT REFERENCES customers(_id),
  subtotal                REAL NOT NULL,
  tax                     REAL NOT NULL,
  discount                REAL NOT NULL DEFAULT 0,
  total                   REAL NOT NULL,
  payment_method          TEXT NOT NULL,           -- CASH | CARD | UPI | OTHER
  created_by              TEXT,
  idempotency_key         TEXT,
  idempotency_fingerprint TEXT,
  created_at              TEXT NOT NULL
);
CREATE UNIQUE INDEX idx_sales_idem ON sales (idempotency_key) WHERE idempotency_key IS NOT NULL;
CREATE INDEX idx_sales_created ON sales (created_at);
CREATE INDEX idx_sales_customer ON sales (customer_id);

CREATE TABLE sale_items (
  _id        TEXT PRIMARY KEY,
  sale_id    TEXT NOT NULL REFERENCES sales(_id) ON DELETE CASCADE,
  product_id TEXT NOT NULL,
  batch_id   TEXT NOT NULL,
  qty        REAL NOT NULL,
  price      REAL NOT NULL,
  cost_price REAL NOT NULL DEFAULT 0,
  discount   REAL NOT NULL DEFAULT 0,              -- item-level discount %
  profit     REAL NOT NULL DEFAULT 0
);
CREATE INDEX idx_sale_items_sale ON sale_items (sale_id);
CREATE INDEX idx_sale_items_product ON sale_items (product_id);

CREATE TABLE counters (id TEXT PRIMARY KEY, seq INTEGER NOT NULL);

CREATE TABLE audit_logs (
  _id       TEXT PRIMARY KEY,
  user_id   TEXT,
  action    TEXT NOT NULL,
  module    TEXT NOT NULL,
  before    TEXT,                                  -- JSON
  after     TEXT,                                  -- JSON
  ip        TEXT,
  browser   TEXT,
  timestamp TEXT NOT NULL
);
CREATE INDEX idx_audit_ts ON audit_logs (timestamp);
CREATE INDEX idx_audit_user ON audit_logs (user_id);
