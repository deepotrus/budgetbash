-- BudgetBash database schema (SQLite)
-- Single source of truth: used by migrate/csv_to_sqlite.py and later by the Rust app (include_str!).
-- Quantities are INTEGER in minor units of the asset: value = qty / assets.unit.

PRAGMA foreign_keys = ON;

CREATE TABLE meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE accounts (
    id             INTEGER PRIMARY KEY,
    name           TEXT NOT NULL UNIQUE,
    kind           TEXT NOT NULL CHECK (kind IN ('bank', 'broker', 'cash', 'wallet')),
    import_profile TEXT                       -- e.g. 'hype'; NULL = manual entry only
);

CREATE TABLE assets (
    code     TEXT PRIMARY KEY,                -- 'EUR', 'SOL', 'IE00BK5BQT80'
    kind     TEXT NOT NULL CHECK (kind IN ('currency', 'etf', 'crypto')),
    decimals INTEGER NOT NULL CHECK (decimals BETWEEN 0 AND 12),
    unit     INTEGER NOT NULL,                -- 10^decimals
    name     TEXT,
    CHECK ((decimals = 0 AND unit = 1)
        OR (decimals = 1 AND unit = 10)
        OR (decimals = 2 AND unit = 100)
        OR (decimals = 3 AND unit = 1000)
        OR (decimals = 4 AND unit = 10000)
        OR (decimals = 5 AND unit = 100000)
        OR (decimals = 6 AND unit = 1000000)
        OR (decimals = 7 AND unit = 10000000)
        OR (decimals = 8 AND unit = 100000000)
        OR (decimals = 9 AND unit = 1000000000)
        OR (decimals = 10 AND unit = 10000000000)
        OR (decimals = 11 AND unit = 100000000000)
        OR (decimals = 12 AND unit = 1000000000000))
);

-- kind: flow       = income or expense, decided by the sign of the leg
--       transfer   = money moving between own accounts (legs sum to 0 per asset)
--       trade      = buy/sell/swap of assets
--       adjustment = reconciliation to a verified checkpoint
CREATE TABLE categories (
    id          INTEGER PRIMARY KEY,
    category    TEXT NOT NULL,
    subcategory TEXT NOT NULL,
    kind        TEXT NOT NULL CHECK (kind IN ('flow', 'transfer', 'trade', 'adjustment')),
    UNIQUE (category, subcategory)
);

CREATE TABLE transactions (
    id          INTEGER PRIMARY KEY,
    category_id INTEGER NOT NULL REFERENCES categories(id),
    description TEXT NOT NULL DEFAULT '',
    status      TEXT NOT NULL DEFAULT 'ok' CHECK (status IN ('ok', 'unmatched')),
    source      TEXT NOT NULL,                -- 'migration', 'import:hype', 'manual'
    import_ref  TEXT UNIQUE                   -- DEPRECATED since schema 2 (always NULL): see legs.import_ref
);

CREATE TABLE legs (
    id             INTEGER PRIMARY KEY,
    transaction_id INTEGER NOT NULL REFERENCES transactions(id) ON DELETE CASCADE,
    account_id     INTEGER NOT NULL REFERENCES accounts(id),
    asset          TEXT NOT NULL REFERENCES assets(code),
    date           TEXT NOT NULL CHECK (date GLOB '[0-9][0-9][0-9][0-9]-[0-1][0-9]-[0-3][0-9]'),
    qty            INTEGER NOT NULL,
    source_ref     TEXT,                      -- 'data/2025/cashflow/2025-03_cashflow.csv:12'
    import_ref     TEXT                       -- schema 2: key of the bank row this leg came from
);
CREATE INDEX legs_by_date    ON legs(date);
CREATE INDEX legs_by_account ON legs(account_id, asset, date);
CREATE INDEX legs_by_txn     ON legs(transaction_id);
CREATE UNIQUE INDEX legs_by_import_ref ON legs(import_ref);   -- one leg per bank row (NULLs allowed)

-- Closing balance of an account/asset at the end of `year`, verified against the real account.
CREATE TABLE checkpoints (
    year        INTEGER NOT NULL,
    account_id  INTEGER NOT NULL REFERENCES accounts(id),
    asset       TEXT NOT NULL REFERENCES assets(code),
    qty         INTEGER NOT NULL,
    verified_on TEXT,
    PRIMARY KEY (year, account_id, asset)
);

CREATE TABLE years (
    year   INTEGER PRIMARY KEY,
    closed INTEGER NOT NULL DEFAULT 0 CHECK (closed IN (0, 1))
);

-- Market prices in EUR, kept forever.
CREATE TABLE prices (
    asset  TEXT NOT NULL REFERENCES assets(code),
    date   TEXT NOT NULL,
    close  TEXT NOT NULL,                     -- exact decimal string
    source TEXT NOT NULL,
    PRIMARY KEY (asset, date)
);

-- ---------------------------------------------------------------------------
-- Closed years are read-only.
-- ---------------------------------------------------------------------------
CREATE TRIGGER legs_closed_year_insert
BEFORE INSERT ON legs
WHEN (SELECT closed FROM years WHERE year = CAST(substr(NEW.date, 1, 4) AS INTEGER)) = 1
BEGIN
    SELECT RAISE(ABORT, 'year is closed');
END;

CREATE TRIGGER legs_closed_year_update
BEFORE UPDATE ON legs
WHEN (SELECT closed FROM years WHERE year = CAST(substr(OLD.date, 1, 4) AS INTEGER)) = 1
  OR (SELECT closed FROM years WHERE year = CAST(substr(NEW.date, 1, 4) AS INTEGER)) = 1
BEGIN
    SELECT RAISE(ABORT, 'year is closed');
END;

CREATE TRIGGER legs_closed_year_delete
BEFORE DELETE ON legs
WHEN (SELECT closed FROM years WHERE year = CAST(substr(OLD.date, 1, 4) AS INTEGER)) = 1
BEGIN
    SELECT RAISE(ABORT, 'year is closed');
END;

-- ---------------------------------------------------------------------------
-- Views (amounts in views are REAL euros / units, for display and charts)
-- ---------------------------------------------------------------------------

-- Opening balances = the oldest checkpoint.
CREATE VIEW v_opening AS
SELECT account_id, asset, qty
FROM checkpoints
WHERE year = (SELECT MIN(year) FROM checkpoints);

-- Closing balance per account/asset at the end of each year.
CREATE VIEW v_balances AS
WITH pairs AS (
    SELECT account_id, asset FROM v_opening
    UNION
    SELECT account_id, asset FROM legs
)
SELECT
    a.name   AS account,
    p.asset  AS asset,
    y.year   AS year,
    COALESCE((SELECT o.qty FROM v_opening o
              WHERE o.account_id = p.account_id AND o.asset = p.asset), 0)
  + COALESCE((SELECT SUM(l.qty) FROM legs l
              WHERE l.account_id = p.account_id AND l.asset = p.asset
                AND CAST(substr(l.date, 1, 4) AS INTEGER) <= y.year), 0) AS qty,
    s.unit   AS unit
FROM pairs p
CROSS JOIN years y
JOIN accounts a ON a.id = p.account_id
JOIN assets s   ON s.code = p.asset;

-- Monthly income / expense / invested (EUR legs only).
CREATE VIEW v_monthly AS
SELECT year, month, kind, SUM(amount) AS total
FROM (
    SELECT
        CAST(substr(l.date, 1, 4) AS INTEGER) AS year,
        CAST(substr(l.date, 6, 2) AS INTEGER) AS month,
        CASE
            WHEN c.kind = 'flow'  AND l.qty > 0 THEN 'income'
            WHEN c.kind = 'flow'  AND l.qty < 0 THEN 'expense'
            WHEN c.kind = 'trade'               THEN 'invested'
        END AS kind,
        CAST(l.qty AS REAL) / s.unit AS amount
    FROM legs l
    JOIN transactions t ON t.id = l.transaction_id
    JOIN categories c   ON c.id = t.category_id
    JOIN assets s       ON s.code = l.asset
    WHERE l.asset = 'EUR'
      AND (c.kind = 'trade' OR (c.kind = 'flow' AND l.qty <> 0))
)
GROUP BY year, month, kind;

-- Daily spending (positive numbers), for the calendar heatmap.
CREATE VIEW v_daily_spend AS
SELECT l.date AS date, -SUM(CAST(l.qty AS REAL) / s.unit) AS total
FROM legs l
JOIN transactions t ON t.id = l.transaction_id
JOIN categories c   ON c.id = t.category_id
JOIN assets s       ON s.code = l.asset
WHERE c.kind = 'flow' AND l.asset = 'EUR' AND l.qty < 0
GROUP BY l.date;

-- Net worth at every month end, from the opening checkpoint to the current month.
-- liquidity = EUR balances; investments = non-currency assets x latest price <= month end.
CREATE VIEW v_networth_monthly AS
WITH RECURSIVE months(month_end) AS (
    SELECT date((SELECT MIN(year) FROM checkpoints) || '-12-31')
    UNION ALL
    SELECT date(month_end, '+1 day', '+1 month', '-1 day')
    FROM months
    WHERE month_end < date('now', 'start of month', '+1 month', '-1 day')
),
asset_list AS (
    SELECT asset FROM v_opening
    UNION
    SELECT asset FROM legs
),
holdings AS (
    SELECT
        m.month_end,
        al.asset,
        COALESCE((SELECT SUM(o.qty) FROM v_opening o WHERE o.asset = al.asset), 0)
      + COALESCE((SELECT SUM(l.qty) FROM legs l
                  WHERE l.asset = al.asset AND l.date <= m.month_end), 0) AS qty
    FROM months m
    CROSS JOIN asset_list al
)
SELECT
    h.month_end,
    SUM(CASE WHEN s.code = 'EUR' THEN CAST(h.qty AS REAL) / s.unit ELSE 0 END) AS liquidity,
    SUM(CASE WHEN s.kind <> 'currency' THEN
            CAST(h.qty AS REAL) / s.unit *
            COALESCE((SELECT CAST(p.close AS REAL) FROM prices p
                      WHERE p.asset = h.asset AND p.date <= h.month_end
                      ORDER BY p.date DESC LIMIT 1), 0)
        ELSE 0 END) AS investments
FROM holdings h
JOIN assets s ON s.code = h.asset
GROUP BY h.month_end;

-- Money put into each asset (cumulative, at each month end): EUR paid in trades that contain
-- exactly one non-EUR leg. Swaps (two asset legs, no EUR) carry no cost; basis of sells is
-- reduced by the EUR received. Good enough for "market value vs contributions".
CREATE VIEW v_cost_basis AS
WITH RECURSIVE months(month_end) AS (
    SELECT date((SELECT MIN(year) FROM checkpoints) || '-12-31')
    UNION ALL
    SELECT date(month_end, '+1 day', '+1 month', '-1 day')
    FROM months
    WHERE month_end < date('now', 'start of month', '+1 month', '-1 day')
),
trade_cash AS (
    SELECT
        al.asset AS asset,
        el.date  AS date,
        -CAST(el.qty AS REAL) / es.unit AS eur
    FROM transactions t
    JOIN categories c ON c.id = t.category_id AND c.kind = 'trade'
    JOIN legs el      ON el.transaction_id = t.id AND el.asset = 'EUR'
    JOIN assets es    ON es.code = el.asset
    JOIN legs al      ON al.transaction_id = t.id AND al.asset <> 'EUR'
    WHERE (SELECT COUNT(*) FROM legs x WHERE x.transaction_id = t.id AND x.asset <> 'EUR') = 1
)
SELECT
    a.code AS asset,
    m.month_end,
    COALESCE((SELECT SUM(tc.eur) FROM trade_cash tc
              WHERE tc.asset = a.code AND tc.date <= m.month_end), 0) AS invested_eur
FROM assets a
CROSS JOIN months m
WHERE a.kind <> 'currency';
