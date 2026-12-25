-- core/db_checkout.py as first written (commit fa04e97), for the upgrade test.
CREATE TABLE IF NOT EXISTS receipts (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    receipt_number  TEXT    NOT NULL UNIQUE,   -- e.g. "#0041"
    user_id         INTEGER NOT NULL,          -- cashier
    session_id      INTEGER NOT NULL,
    subtotal        REAL    NOT NULL DEFAULT 0.0,
    gct_amount      REAL    NOT NULL DEFAULT 0.0,
    discount_amount REAL    NOT NULL DEFAULT 0.0,
    total           REAL    NOT NULL DEFAULT 0.0,
    payment_method  TEXT    NOT NULL DEFAULT 'cash'
                            CHECK(payment_method IN ('cash','card','split')),
    cash_tendered   REAL    DEFAULT NULL,
    card_amount     REAL    DEFAULT NULL,
    change_given    REAL    DEFAULT NULL,
    status          TEXT    NOT NULL DEFAULT 'completed'
                            CHECK(status IN ('completed','voided','refunded')),
    created_at      TEXT    NOT NULL DEFAULT (datetime('now'))
);

CREATE TABLE IF NOT EXISTS receipt_items (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    receipt_id      INTEGER NOT NULL REFERENCES receipts(id) ON DELETE CASCADE,
    product_id      INTEGER NOT NULL,
    barcode         TEXT    NOT NULL,
    product_name    TEXT    NOT NULL,
    quantity        INTEGER NOT NULL DEFAULT 1,
    unit_price      REAL    NOT NULL,
    discount_amount REAL    NOT NULL DEFAULT 0.0,
    gct_amount      REAL    NOT NULL DEFAULT 0.0,
    line_total      REAL    NOT NULL
);
