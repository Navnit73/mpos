-- Inventory: immutable received quantity + supplier link on batches, and one batch number per product.
ALTER TABLE batches ADD COLUMN qty_received REAL;
ALTER TABLE batches ADD COLUMN supplier_id TEXT;
CREATE UNIQUE INDEX idx_batches_product_number ON batches (product_id, batch_number COLLATE NOCASE);
