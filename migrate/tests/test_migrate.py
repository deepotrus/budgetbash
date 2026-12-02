"""Tests for migrate/csv_to_sqlite.py.

Run from the repo root:  python3 -m pytest migrate/tests -q
The real-data test uses $BUDGETBASH_LEGACY_DATA or ~/.local/share/budgetbash/legacy-csv and is
skipped when that folder does not exist. The pandas cross-check is skipped without pandas.
"""
import contextlib
import io
import json
import os
import sqlite3
import sys
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(REPO_ROOT / "migrate"))
sys.path.insert(0, str(REPO_ROOT))

import csv_to_sqlite as m  # noqa: E402

LEGACY_DATA = Path(os.environ.get("BUDGETBASH_LEGACY_DATA",
                                  Path.home() / ".local/share/budgetbash/legacy-csv"))

CONFIG = """
[accounts]
Hype    = { kind = "bank", import_profile = "hype" }
BBVA    = { kind = "bank" }
Cash    = { kind = "cash" }
Directa = { kind = "broker" }
Bitget  = { kind = "broker" }

[custody]
ETFs             = "Directa"
Cryptocurrencies = "Bitget"

[asset_classes]
ETFs             = { kind = "etf", decimals = 6 }
Cryptocurrencies = { kind = "crypto", decimals = 8 }

[currencies]
EUR = 2

[pairing]
transfer_days = 3
invest_days   = 5

[category_remap]
Employment = "Income"
"""

CASHFLOW_HEADER = "Date      ,Type,Coin,Qty      ,Category   ,Subcategory,Description\n"
INVESTMENTS_HEADER = "Date       ,Type  ,Symbol ,Qty  ,Category ,Subcategory ,Description\n"


def make_dataset(tmp_path, cashflow=None, investments=None, inits=None, prices=None, extra_config=""):
    """cashflow/investments: {"2025-01": ["row,...", ...]}; inits: {2025: {...}}; prices: {"SOL": "Date,Close\\n..."}"""
    data = tmp_path / "data"
    for month, rows in (cashflow or {}).items():
        folder = data / month[:4] / "cashflow"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / f"{month}_cashflow.csv").write_text(CASHFLOW_HEADER + "\n".join(rows) + "\n")
    for month, rows in (investments or {}).items():
        folder = data / month[:4] / "investments"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / f"{month}_investments.csv").write_text(INVESTMENTS_HEADER + "\n".join(rows) + "\n")
    for year, init in (inits or {}).items():
        folder = data / str(year)
        folder.mkdir(parents=True, exist_ok=True)
        (folder / f"{year}_init.json").write_text(json.dumps(init))
    for asset, text in (prices or {}).items():
        folder = data / "2025" / "investments" / "exchange"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / f"{asset}-EUR.csv").write_text(text)
    config = tmp_path / "migration.toml"
    config.write_text(CONFIG + extra_config)
    return data, config


def run(tmp_path, data, config, expect_pass=True):
    db = tmp_path / "out" / "budget.db"
    passed, results, report = m.migrate(data, config, db, tmp_path / "out" / "report.txt")
    if expect_pass:
        assert passed, report
    return db, report


def query(db, sql, params=()):
    with sqlite3.connect(db) as conn:
        return conn.execute(sql, params).fetchall()


OPEN_2025 = {"liquidity_eur": {"Hype": 1000, "BBVA": 0, "Cash": 0, "Directa": 0}, "assets": {}}


# ---------------------------------------------------------------------------
# Small made-up data sets
# ---------------------------------------------------------------------------

def test_transfer_sides_one_day_apart_are_paired(tmp_path):
    data, config = make_dataset(tmp_path, cashflow={"2025-01": [
        "2025-01-04,Hype,EUR,-200,Transfer,ToBBVA,to savings",
        "2025-01-05,BBVA,EUR,+200,Transfer,FromHype,",
    ]}, inits={2025: OPEN_2025})
    db, _ = run(tmp_path, data, config)
    rows = query(db, """SELECT t.status, COUNT(l.id), SUM(l.qty) FROM transactions t
                        JOIN legs l ON l.transaction_id = t.id GROUP BY t.id""")
    assert rows == [("ok", 2, 0)]
    dates = query(db, "SELECT date FROM legs ORDER BY qty")
    assert dates == [("2025-01-04",), ("2025-01-05",)]


def test_transfer_without_partner_is_unmatched(tmp_path):
    data, config = make_dataset(tmp_path, cashflow={"2025-01": [
        "2025-01-04,Hype,EUR,-200,Transfer,ToBBVA,",
        "2025-01-20,BBVA,EUR,+200,Transfer,FromHype,",   # 16 days later: too far
    ]}, inits={2025: OPEN_2025})
    db, report = run(tmp_path, data, config)
    statuses = query(db, "SELECT status FROM transactions ORDER BY id")
    assert statuses == [("unmatched",), ("unmatched",)]
    assert "Unmatched transfer legs (2)" in report


def test_swapped_labels_are_paired_by_amount(tmp_path):
    data, config = make_dataset(tmp_path, cashflow={"2025-01": [
        "2025-01-04,Hype,EUR,-30.34,Transfer,FromHype,",
        "2025-01-04,BBVA,EUR,+30.34,Transfer,ToBBVA,",
    ]}, inits={2025: OPEN_2025})
    db, report = run(tmp_path, data, config)
    assert query(db, "SELECT status FROM transactions") == [("ok",)]
    assert "paired by amount only" in report


LINK_SPLIT = """
[[transfer_link]]
refs   = ["2025/cashflow/2025-01_cashflow.csv:2", "2025/cashflow/2025-01_cashflow.csv:3",
          "2025/cashflow/2025-01_cashflow.csv:4"]
reason = "one transfer split in two"
"""


def test_transfer_link_joins_a_split_transfer(tmp_path):
    data, config = make_dataset(tmp_path, cashflow={"2025-01": [
        "2025-01-20,BBVA,EUR,-100,Transfer,ToHype,",
        "2025-01-14,Hype,EUR,+50,Transfer,FromBBVA,",
        "2025-01-20,Hype,EUR,+50,Transfer,FromBBVA,",
    ]}, inits={2025: OPEN_2025}, extra_config=LINK_SPLIT)
    db, report = run(tmp_path, data, config)
    rows = query(db, """SELECT t.status, c.subcategory, COUNT(l.id), SUM(l.qty) FROM transactions t
                        JOIN categories c ON c.id = t.category_id
                        JOIN legs l ON l.transaction_id = t.id GROUP BY t.id""")
    assert rows == [("ok", "Internal", 3, 0)]
    assert "Transfers linked by [[transfer_link]] (1)" in report


def test_transfer_link_must_sum_to_zero(tmp_path):
    data, config = make_dataset(tmp_path, cashflow={"2025-01": [
        "2025-01-20,BBVA,EUR,-100,Transfer,ToHype,",
        "2025-01-14,Hype,EUR,+50,Transfer,FromBBVA,",
        "2025-01-20,Hype,EUR,+40,Transfer,FromBBVA,",
    ]}, inits={2025: OPEN_2025}, extra_config=LINK_SPLIT)
    with pytest.raises(m.MigrationError, match="do not sum to 0"):
        run(tmp_path, data, config)


def test_swap_becomes_one_trade(tmp_path):
    data, config = make_dataset(tmp_path, investments={"2025-02": [
        "2025-02-06,Cryptocurrencies,ETH,-0.01191547,Sell,Swap,Into Solana",
        "2025-02-06,Cryptocurrencies,SOL,+0.16826631,Buy,Holdings,From Ethereum Swap",
    ]}, inits={2025: {"liquidity_eur": {"Hype": 0},
                      "assets": {"Cryptocurrencies": {"ETH": 0.01191547}}}})
    db, _ = run(tmp_path, data, config)
    rows = query(db, """SELECT c.subcategory, t.status, a.name, l.asset, l.qty FROM legs l
                        JOIN transactions t ON t.id = l.transaction_id
                        JOIN categories c ON c.id = t.category_id
                        JOIN accounts a ON a.id = l.account_id ORDER BY l.qty""")
    assert rows == [("Swap", "ok", "Bitget", "ETH", -1191547), ("Swap", "ok", "Bitget", "SOL", 16826631)]


def test_invest_and_buy_with_date_offset_are_linked(tmp_path):
    data, config = make_dataset(
        tmp_path,
        cashflow={"2025-03": ["2025-03-03,Directa,EUR,-137.50,Transfer,Invest,",
                              "2025-03-01,Directa,EUR,+500,Transfer,FromHype,",
                              "2025-03-01,Hype,EUR,-500,Transfer,ToDirecta,"]},
        investments={"2025-03": ["2025-03-05,ETFs,IE00BK5BQT80,1.0,Buy,Holdings,Vanguard FTSE All-World"]},
        inits={2025: OPEN_2025},
        prices={"IE00BK5BQT80": "Date,Close\n2025-02-28,136.10\n2025-03-31,138.00\n"})
    db, report = run(tmp_path, data, config)
    rows = query(db, """SELECT t.status, COUNT(*), GROUP_CONCAT(l.asset) FROM transactions t
                        JOIN categories c ON c.id = t.category_id AND c.kind = 'trade'
                        JOIN legs l ON l.transaction_id = t.id GROUP BY t.id""")
    assert rows == [("ok", 2, "EUR,IE00BK5BQT80")]
    assert "Invest/Buy pairs with date offset (1)" in report
    basis = query(db, "SELECT invested_eur FROM v_cost_basis WHERE asset = 'IE00BK5BQT80' AND month_end = '2025-03-31'")
    assert basis == [(137.5,)]


def test_checkpoint_gap_becomes_adjustment(tmp_path):
    data, config = make_dataset(
        tmp_path,
        cashflow={"2025-06": ["2025-06-10,Cash,EUR,-30,Groceries,Food,"]},
        inits={2025: {"liquidity_eur": {"Cash": 100}, "assets": {}},
               2026: {"liquidity_eur": {"Cash": 50}, "assets": {}}})
    db, report = run(tmp_path, data, config)
    adjustments = query(db, """SELECT l.date, l.qty FROM legs l JOIN transactions t ON t.id = l.transaction_id
                               JOIN categories c ON c.id = t.category_id WHERE c.kind = 'adjustment'""")
    assert adjustments == [("2025-12-31", -2000)]      # 100 - 30 = 70, verified 50 -> -20.00
    assert query(db, "SELECT qty FROM v_balances WHERE account = 'Cash' AND year = 2025") == [(5000,)]
    assert "2025 Cash" in report


def test_closed_year_rejects_changes_open_year_accepts(tmp_path):
    data, config = make_dataset(
        tmp_path,
        cashflow={"2025-06": ["2025-06-10,Cash,EUR,-30,Groceries,Food,"],
                  "2026-01": ["2026-01-10,Cash,EUR,-5,Groceries,Food,"]},
        inits={2025: {"liquidity_eur": {"Cash": 100}, "assets": {}},
               2026: {"liquidity_eur": {"Cash": 70}, "assets": {}}})
    db, _ = run(tmp_path, data, config)
    with sqlite3.connect(db) as conn:
        with pytest.raises(sqlite3.IntegrityError, match="year is closed"):
            conn.execute("UPDATE legs SET qty = 0 WHERE date = '2025-06-10'")
        with pytest.raises(sqlite3.IntegrityError, match="year is closed"):
            conn.execute("DELETE FROM legs WHERE date = '2025-06-10'")
        with pytest.raises(sqlite3.IntegrityError, match="year is closed"):
            conn.execute("UPDATE legs SET date = '2025-12-01' WHERE date = '2026-01-10'")
        conn.execute("UPDATE legs SET qty = -600 WHERE date = '2026-01-10'")   # open year: allowed


def test_category_remap_and_row_fix(tmp_path):
    fix = """
[[row_fix]]
file   = "2025/cashflow/2025-01_cashflow.csv"
line   = 3
reason = "missing comma"
expect = { Category = "GroceriesFood" }
move   = { Subcategory = "Description" }
set    = { Category = "Groceries", Subcategory = "Food" }
"""
    data, config = make_dataset(tmp_path, cashflow={"2025-01": [
        "2025-01-01,Hype,EUR,+2000,Employment,Salary,",
        "2025-01-02,Hype,EUR,-35.12,GroceriesFood,Spesa",
    ]}, inits={2025: OPEN_2025}, extra_config=fix)
    db, _ = run(tmp_path, data, config)
    rows = query(db, """SELECT c.category, c.subcategory, t.description FROM transactions t
                        JOIN categories c ON c.id = t.category_id ORDER BY t.id""")
    assert rows == [("Income", "Salary", ""), ("Groceries", "Food", "Spesa")]


def test_row_fix_with_wrong_expectation_stops(tmp_path):
    fix = """
[[row_fix]]
file   = "2025/cashflow/2025-01_cashflow.csv"
line   = 2
expect = { Date = "2205-01-01" }
set    = { Date = "2025-01-01" }
"""
    data, config = make_dataset(tmp_path, cashflow={"2025-01": ["2025-01-01,Hype,EUR,-1,Other,Other,"]},
                                inits={2025: OPEN_2025}, extra_config=fix)
    with pytest.raises(m.MigrationError, match="row_fix expects"):
        run(tmp_path, data, config)


def test_date_outside_file_month_stops(tmp_path):
    data, config = make_dataset(tmp_path, cashflow={"2025-08": ["2205-08-14,Hype,EUR,-100,Other,Other,"]},
                                inits={2025: OPEN_2025})
    with pytest.raises(m.MigrationError, match="outside the file's month"):
        run(tmp_path, data, config)


def test_too_many_decimals_stops(tmp_path):
    data, config = make_dataset(tmp_path, cashflow={"2025-09": ["2025-09-04,Cash,EUR,-0.599,Other,Other,"]},
                                inits={2025: OPEN_2025})
    with pytest.raises(m.MigrationError, match="more decimals"):
        run(tmp_path, data, config)


def test_existing_database_needs_force_and_is_backed_up(tmp_path):
    data, config = make_dataset(tmp_path, cashflow={"2025-01": ["2025-01-01,Hype,EUR,-1,Other,Other,"]},
                                inits={2025: OPEN_2025})
    db, _ = run(tmp_path, data, config)
    with pytest.raises(m.MigrationError, match="already exists"):
        m.migrate(data, config, db, tmp_path / "out" / "report.txt")
    passed, _, _ = m.migrate(data, config, db, tmp_path / "out" / "report.txt", force=True)
    assert passed
    assert len(list((db.parent / "backups").glob("budget-*.db"))) == 1


# ---------------------------------------------------------------------------
# Full runs
# ---------------------------------------------------------------------------

def test_demo_full_run(tmp_path):
    db, report = run(tmp_path, REPO_ROOT / "demo", REPO_ROOT / "migrate" / "migration.demo.toml")
    assert report.rstrip().endswith("0 failed")


@pytest.mark.skipif(not LEGACY_DATA.is_dir(), reason=f"{LEGACY_DATA} not found")
def test_real_data_full_run(tmp_path):
    db, report = run(tmp_path, LEGACY_DATA, REPO_ROOT / "migrate" / "migration.toml")
    print(report)


@pytest.mark.skipif(not LEGACY_DATA.is_dir(), reason=f"{LEGACY_DATA} not found")
def test_cross_check_with_old_pandas_loader(tmp_path):
    """Yearly totals per account (cash) and per symbol (assets) computed by the old app's loader
    (lib/common.py:load_data) must equal the migrated legs, apart from the row fixes."""
    pytest.importorskip("pandas")
    from lib.common import load_data

    db, _ = run(tmp_path, LEGACY_DATA, REPO_ROOT / "migrate" / "migration.toml")
    years = sorted(int(p.name) for p in LEGACY_DATA.iterdir() if p.name.isdigit())
    for year in years:
        with contextlib.redirect_stdout(io.StringIO()):
            cashflow = load_data("cashflow", LEGACY_DATA, year)
            investments = load_data("investments", LEGACY_DATA, year)
        old_cash = cashflow.groupby("Type")["Qty"].sum().to_dict()
        new_cash = dict(query(db, """SELECT a.name, SUM(l.qty) / 100.0 FROM legs l JOIN accounts a ON a.id = l.account_id
                                    WHERE l.asset = 'EUR' AND substr(l.date, 1, 4) = ? AND l.source_ref NOT LIKE 'checkpoint:%'
                                    GROUP BY a.name""", (str(year),)))
        for account in set(old_cash) | set(new_cash):
            # 0.001 tolerance: the -0.599 -> -0.60 row fix
            assert abs(old_cash.get(account, 0) - new_cash.get(account, 0)) < 0.0011, (year, account)

        old_assets = investments.groupby("Symbol")["Qty"].sum().to_dict()
        new_assets = dict(query(db, """SELECT l.asset, SUM(CAST(l.qty AS REAL) / s.unit) FROM legs l
                                      JOIN assets s ON s.code = l.asset
                                      WHERE s.kind <> 'currency' AND substr(l.date, 1, 4) = ?
                                        AND l.source_ref NOT LIKE 'checkpoint:%' GROUP BY l.asset""", (str(year),)))
        for symbol in set(old_assets) | set(new_assets):
            assert abs(old_assets.get(symbol, 0) - new_assets.get(symbol, 0)) < 1e-9, (year, symbol)
