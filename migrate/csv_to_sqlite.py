#!/usr/bin/env python3
"""One-off migration: BudgetBash CSV data -> SQLite (schema/schema.sql).

Reads the per-month CSVs, the <Y>_init.json checkpoints and the stored market prices, links the
two sides of transfers and the cash/asset sides of trades, and writes one SQLite database.
The source data is only read. The database is built in <db>.tmp and only renamed into place when
every verification check passes.

Usage:
    python3 migrate/csv_to_sqlite.py --data ~/.local/share/budgetbash/legacy-csv
    python3 migrate/csv_to_sqlite.py --data demo --config migrate/migration.demo.toml --db demo/budget.db

Ends with a single line:  MIGRATION: PASS <n> checks, 0 failed   (or FAIL ...)
Standard library only.
"""
import argparse
import csv
import datetime
import json
import os
import re
import sqlite3
import sys
import tomllib
from dataclasses import dataclass, field
from decimal import Decimal, InvalidOperation
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCHEMA_PATH = REPO_ROOT / "schema" / "schema.sql"
DEFAULT_CONFIG = REPO_ROOT / "migrate" / "migration.toml"
SCHEMA_VERSION = "2"

CASHFLOW_COLUMNS = ["Date", "Type", "Coin", "Qty", "Category", "Subcategory", "Description"]
INVESTMENTS_COLUMNS = ["Date", "Type", "Symbol", "Qty", "Category", "Subcategory", "Description"]
ISIN_RE = re.compile(r"^[A-Z]{2}[A-Z0-9]{9}[0-9]$")
TRANSFER_RE = re.compile(r"^(To|From)(.+)$")


class MigrationError(Exception):
    pass


# ---------------------------------------------------------------------------
# Data structures
# ---------------------------------------------------------------------------

@dataclass
class Row:
    """One data row of a CSV file, after fixes and remaps."""
    order: int            # global reading order, used for deterministic tie-breaks
    source_ref: str       # '2025/cashflow/2025-03_cashflow.csv:12'
    kind: str             # 'cashflow' or 'investments'
    date: str
    account: str          # cashflow: column Type; investments: custody account of the asset class
    asset: str            # cashflow: column Coin; investments: column Symbol
    qty: Decimal
    category: str
    subcategory: str
    description: str
    asset_class: str = ""

    @property
    def day(self):
        return datetime.date.fromisoformat(self.date)


@dataclass
class Leg:
    account: str
    asset: str
    date: str
    qty: Decimal
    source_ref: str


@dataclass
class TxnPlan:
    category: str
    subcategory: str
    kind: str             # flow | transfer | trade | adjustment
    description: str
    status: str           # ok | unmatched
    legs: list


@dataclass
class Report:
    lines: dict = field(default_factory=dict)

    def add(self, section, text):
        self.lines.setdefault(section, []).append(text)

    def render(self):
        out = []
        for section, texts in self.lines.items():
            out.append(f"== {section} ({len(texts)})")
            out.extend(f"  {t}" for t in texts)
            out.append("")
        return "\n".join(out)


def leg_of(row):
    return Leg(row.account, row.asset, row.date, row.qty, row.source_ref)


def days_between(a, b):
    return abs((datetime.date.fromisoformat(a) - datetime.date.fromisoformat(b)).days)


# ---------------------------------------------------------------------------
# Reading
# ---------------------------------------------------------------------------

def load_config(path):
    with open(path, "rb") as f:
        config = tomllib.load(f)
    for key in ["accounts", "custody", "asset_classes", "currencies", "pairing"]:
        if key not in config:
            raise MigrationError(f"{path}: missing section [{key}]")
    for asset_class, account in config["custody"].items():
        if account not in config["accounts"]:
            raise MigrationError(f"custody {asset_class} -> {account}: account not listed in [accounts]")
    config.setdefault("category_remap", {})
    config.setdefault("row_fix", [])
    config.setdefault("transfer_link", [])
    return config


def apply_row_fix(values, fix, source_ref):
    for column, expected in fix.get("expect", {}).items():
        if values.get(column) != expected:
            raise MigrationError(
                f"{source_ref}: row_fix expects {column}={expected!r}, found {values.get(column)!r}")
    for from_column, to_column in fix.get("move", {}).items():
        values[to_column] = values[from_column]
    for column, value in fix.get("set", {}).items():
        values[column] = value
    return values


def read_csv_file(data_dir, rel_path, kind, config, fixes, state, report):
    """Read one monthly CSV strictly. Returns the list of Rows (blank rows skipped)."""
    columns = CASHFLOW_COLUMNS if kind == "cashflow" else INVESTMENTS_COLUMNS
    match = re.search(r"(\d{4})-(\d{2})_", rel_path)
    file_month = f"{match.group(1)}-{match.group(2)}"
    rows = []
    with open(data_dir / rel_path, newline="", encoding="utf-8") as f:
        reader = csv.reader(f)
        header = [h.strip() for h in next(reader)]
        if header != columns:
            raise MigrationError(f"{rel_path}: unexpected header {header}")
        for raw in reader:
            line = reader.line_num
            source_ref = f"{rel_path}:{line}"
            fields = [x.strip() for x in raw]
            if not any(fields):
                state["blank_rows"] += 1
                continue
            if len(fields) == 6:          # no description and no trailing comma
                fields.append("")
            if len(fields) != 7:
                raise MigrationError(f"{source_ref}: expected 7 fields, found {len(fields)}: {raw}")
            values = dict(zip(columns, fields))

            fix = fixes.pop((rel_path, line), None)
            if fix is not None:
                values = apply_row_fix(values, fix, source_ref)
                report.add("Row fixes applied", f"{source_ref}: {fix.get('reason', '')}")

            try:
                datetime.date.fromisoformat(values["Date"])
            except ValueError:
                raise MigrationError(f"{source_ref}: invalid date {values['Date']!r}")
            if values["Date"][:7] != file_month:
                raise MigrationError(
                    f"{source_ref}: date {values['Date']} is outside the file's month {file_month}"
                    " (add a [[row_fix]])")
            try:
                qty = Decimal(values["Qty"])
            except InvalidOperation:
                raise MigrationError(f"{source_ref}: invalid quantity {values['Qty']!r}")

            if kind == "cashflow":
                account = values["Type"]
                if account not in config["accounts"]:
                    raise MigrationError(f"{source_ref}: account {account!r} not listed in [accounts]")
                asset = values["Coin"]
                if asset not in config["currencies"]:
                    raise MigrationError(f"{source_ref}: currency {asset!r} not listed in [currencies]")
                category = values["Category"]
                if category in config["category_remap"]:
                    new_category = config["category_remap"][category]
                    state["remaps"][(category, new_category)] = state["remaps"].get((category, new_category), 0) + 1
                    category = new_category
                asset_class = ""
            else:
                asset_class = values["Type"]
                if asset_class not in config["custody"]:
                    raise MigrationError(f"{source_ref}: asset class {asset_class!r} not listed in [custody]")
                account = config["custody"][asset_class]
                asset = values["Symbol"]
                category = values["Category"]

            state["order"] += 1
            rows.append(Row(
                order=state["order"], source_ref=source_ref, kind=kind, date=values["Date"],
                account=account, asset=asset, qty=qty, category=category,
                subcategory=values["Subcategory"], description=values["Description"],
                asset_class=asset_class))
    return rows


def read_all_rows(data_dir, config, report):
    fixes = {(fix["file"], fix["line"]): fix for fix in config["row_fix"]}
    state = {"order": 0, "blank_rows": 0, "remaps": {}}
    rows = []
    for kind in ["cashflow", "investments"]:
        for path in sorted(data_dir.glob(f"[0-9][0-9][0-9][0-9]/{kind}/*_{kind}.csv")):
            rel_path = path.relative_to(data_dir).as_posix()
            rows.extend(read_csv_file(data_dir, rel_path, kind, config, fixes, state, report))
    if fixes:
        raise MigrationError(f"row_fix entries that matched no row: {sorted(fixes)}")
    for (old, new), count in sorted(state["remaps"].items()):
        report.add("Category remaps", f"{old} -> {new}: {count} rows")
    return rows, state["blank_rows"]


def read_checkpoints(data_dir, config):
    """<Y>_init.json is the verified closing balance of year Y-1.
    Returns {year: {(account, asset): Decimal}} and {symbol: asset_class}."""
    checkpoints = {}
    symbol_class = {}
    for path in sorted(data_dir.glob("[0-9][0-9][0-9][0-9]/[0-9][0-9][0-9][0-9]_init.json")):
        year = int(path.parent.name) - 1
        with open(path) as f:
            init = json.load(f, parse_float=Decimal, parse_int=Decimal)
        balances = {}
        for account, qty in init.get("liquidity_eur", {}).items():
            if account not in config["accounts"]:
                raise MigrationError(f"{path}: account {account!r} not listed in [accounts]")
            balances[(account, "EUR")] = qty
        for asset_class, symbols in init.get("assets", {}).items():
            if asset_class not in config["custody"]:
                raise MigrationError(f"{path}: asset class {asset_class!r} not listed in [custody]")
            for symbol, qty in symbols.items():
                balances[(config["custody"][asset_class], symbol)] = qty
                symbol_class[symbol] = asset_class
        checkpoints[year] = balances
    if not checkpoints:
        raise MigrationError(f"no <Y>/<Y>_init.json found under {data_dir}")
    return checkpoints, symbol_class


def read_prices(data_dir, report):
    """Returns {(asset, date): (Decimal close, source)}. Later files win on conflicts."""
    files = []
    for path in sorted(data_dir.glob("[0-9][0-9][0-9][0-9]/investments/exchange/*.csv")):
        files.append((path, path.stem, "exchange"))
    for path in sorted(data_dir.glob("cache/cache_*.csv")):
        files.append((path, path.stem.removeprefix("cache_"), "cache"))

    prices = {}
    stats = {"rows": 0, "duplicates": 0, "conflicts": 0, "skipped": 0}
    for path, stem, source in files:
        if not stem.endswith("-EUR"):
            report.add("Price files skipped", f"{path.relative_to(data_dir)}: not a EUR price file")
            continue
        asset = stem.removesuffix("-EUR")
        with open(path, newline="") as f:
            reader = csv.DictReader(f)
            for record in reader:
                date = record["Date"].strip()[:10]
                close_text = (record.get("Close") or "").strip()
                if not close_text or close_text.lower() == "nan":
                    stats["skipped"] += 1
                    report.add("Price rows skipped",
                               f"{path.relative_to(data_dir)}:{reader.line_num}: empty close")
                    continue
                close = Decimal(close_text)
                stats["rows"] += 1
                key = (asset, date)
                if key in prices:
                    if prices[key][0] == close:
                        stats["duplicates"] += 1
                    else:
                        stats["conflicts"] += 1
                        report.add("Price conflicts (later file wins)",
                                   f"{asset} {date}: {prices[key][0]} -> {close} ({path.relative_to(data_dir)})")
                prices[key] = (close, source)
    return prices, stats


# ---------------------------------------------------------------------------
# Building transactions
# ---------------------------------------------------------------------------

def plan_transfer_links(transfer_rows, links, report):
    """Explicit [[transfer_link]] entries: the listed rows become one transfer, whatever their
    dates or count (e.g. one -100 split into two +50). Returns (plans, set of linked row orders)."""
    by_ref = {row.source_ref: row for row in transfer_rows}
    plans = []
    linked = set()
    for link in links:
        refs = link.get("refs", [])
        if len(refs) < 2:
            raise MigrationError(f"transfer_link {refs}: needs at least 2 refs")
        rows = []
        for ref in refs:
            if ref not in by_ref:
                raise MigrationError(f"transfer_link: {ref} is not a Transfer row (or does not exist)")
            row = by_ref[ref]
            if row.order in linked:
                raise MigrationError(f"transfer_link: {ref} is used in more than one link")
            linked.add(row.order)
            rows.append(row)
        totals = {}
        for row in rows:
            totals[row.asset] = totals.get(row.asset, Decimal(0)) + row.qty
        if any(total != 0 for total in totals.values()):
            raise MigrationError(f"transfer_link {refs}: amounts do not sum to 0 ({totals})")
        if len({row.account for row in rows}) < 2:
            raise MigrationError(f"transfer_link {refs}: all rows are on the same account")
        rows.sort(key=lambda r: (r.qty >= 0, r.date, r.order))   # outgoing legs first
        description = link.get("description") or " | ".join(
            dict.fromkeys(r.description for r in rows if r.description))
        plans.append(TxnPlan("Transfer", "Internal", "transfer", description, "ok", [leg_of(r) for r in rows]))
        report.add("Transfers linked by [[transfer_link]]",
                   " + ".join(f"{r.date} {r.account} {r.qty}" for r in rows)
                   + (f"  ({link['reason']})" if link.get("reason") else ""))
    return plans, linked


def plan_transfers(transfer_rows, max_days, links, report):
    """Explicit links first. Then pair To<B> on account A with From<A> on account B (opposite
    amount, close dates). Second pass pairs leftovers by amount and date only (inconsistent labels)."""
    plans, linked = plan_transfer_links(transfer_rows, links, report)
    n_linked = len(plans)
    unpaired = sorted((r for r in transfer_rows if r.order not in linked), key=lambda r: (r.date, r.order))

    def pick(candidates, row):
        if not candidates:
            return None
        return min(candidates, key=lambda c: (days_between(c.date, row.date), c.order))

    def make_plan(out_row, in_row):
        descriptions = [d for d in [out_row.description, in_row.description] if d]
        description = " | ".join(dict.fromkeys(descriptions))
        return TxnPlan("Transfer", "Internal", "transfer", description, "ok",
                       [leg_of(out_row), leg_of(in_row)])

    # Pass 1: labels agree.
    paired = set()
    for row in unpaired:
        if row.order in paired:
            continue
        match = TRANSFER_RE.match(row.subcategory)
        if not match or match.group(1) != "To":
            continue
        target = match.group(2)
        candidates = [
            c for c in unpaired
            if c.order not in paired and c.order != row.order
            and c.account == target and c.subcategory == f"From{row.account}"
            and c.qty == -row.qty and days_between(c.date, row.date) <= max_days
        ]
        partner = pick(candidates, row)
        if partner is not None:
            paired.update([row.order, partner.order])
            out_row, in_row = (row, partner) if row.qty < 0 else (partner, row)
            plans.append(make_plan(out_row, in_row))
    pass1 = len(plans) - n_linked

    # Pass 2: labels inconsistent, pair by opposite amount on another account.
    for row in unpaired:
        if row.order in paired:
            continue
        candidates = [
            c for c in unpaired
            if c.order not in paired and c.order != row.order
            and c.account != row.account and c.qty == -row.qty
            and days_between(c.date, row.date) <= max_days
        ]
        partner = pick(candidates, row)
        if partner is not None:
            paired.update([row.order, partner.order])
            out_row, in_row = (row, partner) if row.qty < 0 else (partner, row)
            plans.append(make_plan(out_row, in_row))
            report.add("Transfers paired by amount only (labels inconsistent)",
                       f"{out_row.date} {out_row.account} {out_row.qty} [{out_row.subcategory}] <-> "
                       f"{in_row.date} {in_row.account} +{in_row.qty} [{in_row.subcategory}]  "
                       f"({out_row.source_ref}, {in_row.source_ref})")

    pass2 = len(plans) - n_linked - pass1

    # Leftovers: unmatched, keep the original subcategory as a hint for later matching.
    unmatched = 0
    for row in unpaired:
        if row.order in paired:
            continue
        unmatched += 1
        plans.append(TxnPlan("Transfer", row.subcategory, "transfer", row.description, "unmatched",
                             [leg_of(row)]))
        report.add("Unmatched transfer legs",
                   f"{row.date} {row.account} {row.qty} [{row.subcategory}] {row.description}  ({row.source_ref})")

    report.add("Summary", f"transfers paired: {n_linked} by [[transfer_link]], {pass1} by label, {pass2} by amount only, {unmatched} unmatched legs")
    return plans


def latest_price(price_series, asset, date):
    best = None
    for price_date, close in price_series.get(asset, []):
        if price_date <= date:
            best = close
        else:
            break
    return best


def plan_trades(invest_rows, buy_rows, swap_rows, sell_rows, max_days, price_series, report):
    plans = []
    used_buys = set()

    # Swaps: Sell/Swap + Buy of another asset, same account, same date.
    for sell in sorted(swap_rows, key=lambda r: (r.date, r.order)):
        candidates = [b for b in buy_rows
                      if b.order not in used_buys and b.account == sell.account
                      and b.date == sell.date and b.asset != sell.asset]
        if candidates:
            buy = min(candidates, key=lambda b: b.order)
            used_buys.add(buy.order)
            description = " | ".join(dict.fromkeys(d for d in [sell.description, buy.description] if d))
            plans.append(TxnPlan("Trade", "Swap", "trade", description, "ok", [leg_of(sell), leg_of(buy)]))
            report.add("Swaps", f"{sell.date} {sell.account}: {sell.qty} {sell.asset} -> +{buy.qty} {buy.asset}")
        else:
            plans.append(TxnPlan("Trade", "Sell", "trade", sell.description, "unmatched", [leg_of(sell)]))
            report.add("Unmatched trade legs", f"{sell.date} swap sell without buy: {sell.qty} {sell.asset} ({sell.source_ref})")

    for sell in sell_rows:
        plans.append(TxnPlan("Trade", "Sell", "trade", sell.description, "unmatched", [leg_of(sell)]))
        report.add("Unmatched trade legs", f"{sell.date} sell without cash leg: {sell.qty} {sell.asset} ({sell.source_ref})")

    # Invest cash rows + Buy rows on the same account.
    offsets = 0
    pairs = 0
    for cash in sorted(invest_rows, key=lambda r: (r.date, r.order)):
        candidates = [b for b in buy_rows
                      if b.order not in used_buys and b.account == cash.account
                      and days_between(b.date, cash.date) <= max_days]
        if not candidates:
            plans.append(TxnPlan("Trade", "Buy", "trade", cash.description, "unmatched", [leg_of(cash)]))
            report.add("Unmatched trade legs",
                       f"{cash.date} {cash.account} invest cash {cash.qty} without buy row ({cash.source_ref})")
            continue
        buy = min(candidates, key=lambda b: (days_between(b.date, cash.date), b.order))
        used_buys.add(buy.order)
        pairs += 1
        if buy.date != cash.date:
            offsets += 1
            report.add("Invest/Buy pairs with date offset",
                       f"cash {cash.date} {cash.qty} <-> buy {buy.date} +{buy.qty} {buy.asset}")
        description = buy.description or cash.description
        plans.append(TxnPlan("Trade", "Buy", "trade", description, "ok", [leg_of(cash), leg_of(buy)]))
        # Sanity check of the pairing: implied price vs market price.
        if buy.qty != 0:
            implied = -cash.qty / buy.qty
            market = latest_price(price_series, buy.asset, buy.date)
            if market and abs(implied - market) / market > Decimal("0.15"):
                report.add("Invest/Buy pairs with implied price >15% off the market price",
                           f"{buy.date} {buy.asset}: implied {implied:.2f} vs market {market} ({cash.source_ref})")

    for buy in buy_rows:
        if buy.order not in used_buys:
            plans.append(TxnPlan("Trade", "Buy", "trade", buy.description, "unmatched", [leg_of(buy)]))
            report.add("Unmatched trade legs",
                       f"{buy.date} buy without invest cash row: +{buy.qty} {buy.asset} ({buy.source_ref})")

    report.add("Summary", f"invest/buy pairs: {pairs} ({offsets} with date offset)")
    return plans


def plan_transactions(rows, config, price_series, report):
    plans = []
    transfer_rows, invest_rows = [], []
    buy_rows, swap_rows, sell_rows = [], [], []
    dropped = []

    for row in rows:
        if row.kind == "cashflow":
            if row.category == "Transfer" and row.subcategory == "Invest":
                invest_rows.append(row)
            elif row.category == "Transfer":
                transfer_rows.append(row)
            else:
                plans.append(TxnPlan(row.category, row.subcategory, "flow", row.description, "ok", [leg_of(row)]))
        else:
            if row.category == "State":
                if row.qty != 0:
                    raise MigrationError(f"{row.source_ref}: State row with non-zero quantity {row.qty}")
                dropped.append(row)
            elif row.category == "Buy":
                buy_rows.append(row)
            elif row.category == "Sell" and row.subcategory == "Swap":
                swap_rows.append(row)
            elif row.category == "Sell":
                sell_rows.append(row)
            else:
                raise MigrationError(f"{row.source_ref}: unknown investments category {row.category!r}")

    plans += plan_transfers(transfer_rows, config["pairing"]["transfer_days"], config["transfer_link"], report)
    plans += plan_trades(invest_rows, buy_rows, swap_rows, sell_rows,
                         config["pairing"]["invest_days"], price_series, report)
    report.add("Summary", f"dropped State rows (qty 0 markers): {len(dropped)}")
    return plans, dropped


def plan_adjustments(plans, checkpoints, report):
    """Make checkpoint(Y-1) + legs(Y) == checkpoint(Y) hold exactly, with explicit adjustments."""
    years = sorted(checkpoints)
    first = years[0]
    for prev, year in zip(years, years[1:]):
        if year != prev + 1:
            raise MigrationError(f"checkpoints are not consecutive: {prev} -> {year}")

    sums = {}
    for plan in plans:
        for leg in plan.legs:
            leg_year = int(leg.date[:4])
            if leg_year <= first:
                raise MigrationError(f"{leg.source_ref}: dated before/at the opening checkpoint year {first}")
            key = (leg_year, leg.account, leg.asset)
            sums[key] = sums.get(key, Decimal(0)) + leg.qty

    adjustments = []
    for year in years[1:]:
        keys = set(checkpoints[year - 1]) | set(checkpoints[year])
        keys |= {(acc, asset) for (y, acc, asset) in sums if y == year}
        for account, asset in sorted(keys):
            expected = checkpoints[year - 1].get((account, asset), Decimal(0)) + sums.get((year, account, asset), Decimal(0))
            actual = checkpoints[year].get((account, asset), Decimal(0))
            diff = actual - expected
            if diff != 0:
                leg = Leg(account, asset, f"{year}-12-31", diff, f"checkpoint:{year}")
                adjustments.append(TxnPlan("Adjustment", "Reconciliation", "adjustment",
                                           f"Reconciliation to verified {year} closing balance", "ok", [leg]))
                report.add("Adjustments (checkpoint gaps)",
                           f"{year} {account:10s} {asset:14s} {diff:+}  (computed {expected}, checkpoint {actual})")
    return adjustments


# ---------------------------------------------------------------------------
# Writing
# ---------------------------------------------------------------------------

def to_minor(value, unit, where):
    scaled = value * unit
    if scaled != scaled.to_integral_value():
        raise MigrationError(f"{where}: {value} has more decimals than the asset allows (unit {unit})")
    return int(scaled)


def build_assets(config, rows, checkpoints, symbol_class, prices, report):
    """{code: (kind, decimals, name)}"""
    assets = {}
    for code, decimals in config["currencies"].items():
        assets[code] = ("currency", decimals, code)

    classes = dict(symbol_class)
    names = {}
    for row in rows:
        if row.kind == "investments":
            classes[row.asset] = row.asset_class
            if row.category == "State" and row.description:
                names[row.asset] = row.description
    for (asset, _date) in prices:
        if asset not in classes and asset not in assets:
            guessed = "ETFs" if ISIN_RE.match(asset) else "Cryptocurrencies"
            classes[asset] = guessed
            report.add("Asset class guessed (prices only, never held)", f"{asset} -> {guessed}")
    for code, asset_class in classes.items():
        if asset_class not in config["asset_classes"]:
            raise MigrationError(f"asset class {asset_class!r} of {code} not listed in [asset_classes]")
        spec = config["asset_classes"][asset_class]
        assets[code] = (spec["kind"], spec["decimals"], names.get(code, code))
    return assets


def write_database(db_path, config, assets, plans, checkpoints, prices):
    conn = sqlite3.connect(db_path)
    conn.execute("PRAGMA foreign_keys = ON")
    conn.executescript(SCHEMA_PATH.read_text())

    with conn:
        conn.execute("INSERT INTO meta(key, value) VALUES ('schema_version', ?)", (SCHEMA_VERSION,))
        conn.execute("INSERT INTO meta(key, value) VALUES ('migrated_at', ?)",
                     (datetime.datetime.now().isoformat(timespec="seconds"),))

        account_ids = {}
        for name, spec in config["accounts"].items():
            cur = conn.execute("INSERT INTO accounts(name, kind, import_profile) VALUES (?, ?, ?)",
                               (name, spec["kind"], spec.get("import_profile")))
            account_ids[name] = cur.lastrowid

        units = {}
        for code, (kind, decimals, name) in sorted(assets.items()):
            units[code] = 10 ** decimals
            conn.execute("INSERT INTO assets(code, kind, decimals, unit, name) VALUES (?, ?, ?, ?, ?)",
                         (code, kind, decimals, units[code], name))

        category_ids = {}
        for plan in plans:
            key = (plan.category, plan.subcategory)
            if key in category_ids:
                if category_ids[key][1] != plan.kind:
                    raise MigrationError(f"category {key} used as both {category_ids[key][1]} and {plan.kind}")
                continue
            cur = conn.execute("INSERT INTO categories(category, subcategory, kind) VALUES (?, ?, ?)",
                               (plan.category, plan.subcategory, plan.kind))
            category_ids[key] = (cur.lastrowid, plan.kind)

        leg_years = {int(leg.date[:4]) for plan in plans for leg in plan.legs}
        all_years = range(min(checkpoints), max(leg_years | set(checkpoints)) + 1)
        for year in all_years:
            conn.execute("INSERT INTO years(year, closed) VALUES (?, 0)", (year,))

        for plan in plans:
            cur = conn.execute(
                "INSERT INTO transactions(category_id, description, status, source) VALUES (?, ?, ?, 'migration')",
                (category_ids[(plan.category, plan.subcategory)][0], plan.description, plan.status))
            txn_id = cur.lastrowid
            for leg in plan.legs:
                conn.execute(
                    "INSERT INTO legs(transaction_id, account_id, asset, date, qty, source_ref) VALUES (?, ?, ?, ?, ?, ?)",
                    (txn_id, account_ids[leg.account], leg.asset, leg.date,
                     to_minor(leg.qty, units[leg.asset], leg.source_ref), leg.source_ref))

        for year, balances in checkpoints.items():
            for (account, asset), qty in balances.items():
                conn.execute("INSERT INTO checkpoints(year, account_id, asset, qty, verified_on) VALUES (?, ?, ?, ?, NULL)",
                             (year, account_ids[account], asset,
                              to_minor(qty, units[asset], f"checkpoint {year} {account} {asset}")))

        for (asset, date), (close, source) in sorted(prices.items()):
            conn.execute("INSERT INTO prices(asset, date, close, source) VALUES (?, ?, ?, ?)",
                         (asset, date, str(close), source))

        # Close every year that has a verified closing checkpoint (after all inserts).
        for year in checkpoints:
            conn.execute("UPDATE years SET closed = 1 WHERE year = ?", (year,))
    return conn


# ---------------------------------------------------------------------------
# Verification
# ---------------------------------------------------------------------------

def verify(conn, rows, dropped, checkpoints, prices, config):
    """Returns a list of (check name, ok, detail)."""
    results = []

    def check(name, ok, detail=""):
        results.append((name, bool(ok), detail))

    # 1. Row accounting: every data row is one leg or a reported dropped row.
    leg_refs = [r[0] for r in conn.execute("SELECT source_ref FROM legs WHERE source_ref NOT LIKE 'checkpoint:%'")]
    expected = {r.source_ref for r in rows} - {r.source_ref for r in dropped}
    check("row accounting: no row migrated twice", len(leg_refs) == len(set(leg_refs)),
          f"{len(leg_refs) - len(set(leg_refs))} duplicates")
    check("row accounting: every row is a leg or dropped", set(leg_refs) == expected,
          f"missing {sorted(expected - set(leg_refs))[:5]}, extra {sorted(set(leg_refs) - expected)[:5]}")

    # 2. Checkpoints: v_balances at each closed year == checkpoint.
    account_names = dict(conn.execute("SELECT id, name FROM accounts"))
    units = dict(conn.execute("SELECT code, unit FROM assets"))
    first = min(checkpoints)
    for year in sorted(checkpoints):
        if year == first:
            continue
        balances = {(acc, asset): qty for acc, asset, qty in
                    conn.execute("SELECT account, asset, qty FROM v_balances WHERE year = ?", (year,))}
        stored = {(account_names[a], asset): qty for a, asset, qty in
                  conn.execute("SELECT account_id, asset, qty FROM checkpoints WHERE year = ?", (year,))}
        keys = set(balances) | set(stored)
        bad = [(k, balances.get(k, 0), stored.get(k, 0)) for k in sorted(keys) if balances.get(k, 0) != stored.get(k, 0)]
        check(f"checkpoint {year}: v_balances == verified balance ({len(keys)} account/asset)", not bad, f"{bad[:5]}")

    # 3. Raw cross-check: per year/account/asset sums of the CSV rows == sums of the migrated legs.
    raw = {}
    for row in rows:
        key = (int(row.date[:4]), row.account, row.asset)
        raw[key] = raw.get(key, 0) + to_minor(row.qty, units[row.asset], row.source_ref)
    db = {}
    for year, account, asset, total in conn.execute(
            "SELECT CAST(substr(l.date,1,4) AS INTEGER), a.name, l.asset, SUM(l.qty) FROM legs l "
            "JOIN accounts a ON a.id = l.account_id WHERE l.source_ref NOT LIKE 'checkpoint:%' "
            "GROUP BY 1, 2, 3"):
        db[(year, account, asset)] = total
    raw = {k: v for k, v in raw.items() if v != 0}
    db = {k: v for k, v in db.items() if v != 0}
    bad = [k for k in set(raw) | set(db) if raw.get(k) != db.get(k)]
    check(f"raw CSV sums == migrated legs ({len(raw)} year/account/asset groups)", not bad, f"{sorted(bad)[:5]}")

    # 4. Transfers: matched transfers (pairs or explicit links) sum to 0 over >= 2 accounts.
    bad = conn.execute("""
        SELECT t.id FROM transactions t JOIN categories c ON c.id = t.category_id
        JOIN legs l ON l.transaction_id = t.id
        WHERE c.kind = 'transfer' AND t.status = 'ok'
        GROUP BY t.id
        HAVING COUNT(*) < 2 OR SUM(l.qty) <> 0 OR COUNT(DISTINCT l.account_id) < 2""").fetchall()
    total = conn.execute("""SELECT COUNT(*) FROM transactions t JOIN categories c ON c.id = t.category_id
                            WHERE c.kind = 'transfer' AND t.status = 'ok'""").fetchone()[0]
    check(f"transfers balanced: {total} paired transfers sum to 0", not bad, f"{bad[:5]}")

    # 5. Prices: every distinct (asset, date) from the files is stored.
    stored_prices = conn.execute("SELECT COUNT(*) FROM prices").fetchone()[0]
    check(f"prices stored: {stored_prices} rows", stored_prices == len(prices), f"expected {len(prices)}")

    # 6. Closed years are read-only, open years are writable.
    closed_year = max(y for y in checkpoints)
    open_years = [y for (y,) in conn.execute("SELECT year FROM years WHERE closed = 0")]
    some_txn = conn.execute("SELECT id FROM transactions LIMIT 1").fetchone()[0]
    some_account = conn.execute("SELECT id FROM accounts LIMIT 1").fetchone()[0]
    conn.execute("SAVEPOINT trigger_test")
    try:
        conn.execute("INSERT INTO legs(transaction_id, account_id, asset, date, qty) VALUES (?, ?, 'EUR', ?, 1)",
                     (some_txn, some_account, f"{closed_year}-06-15"))
        check(f"closed year {closed_year} rejects new legs", False, "insert succeeded")
    except sqlite3.IntegrityError as e:
        check(f"closed year {closed_year} rejects new legs", "year is closed" in str(e), str(e))
    if open_years:
        try:
            conn.execute("INSERT INTO legs(transaction_id, account_id, asset, date, qty) VALUES (?, ?, 'EUR', ?, 1)",
                         (some_txn, some_account, f"{open_years[0]}-06-15"))
            check(f"open year {open_years[0]} accepts new legs", True)
        except sqlite3.IntegrityError as e:
            check(f"open year {open_years[0]} accepts new legs", False, str(e))
    conn.execute("ROLLBACK TO trigger_test")
    conn.execute("RELEASE trigger_test")

    # 7. v_networth_monthly at each checkpoint == value of the checkpoint (computed here in Python).
    series = price_series_from(prices)
    networth = {d: (liq, inv) for d, liq, inv in conn.execute(
        "SELECT month_end, liquidity, investments FROM v_networth_monthly")}
    for year in sorted(checkpoints):
        date = f"{year}-12-31"
        liquidity = sum((qty for (acc, asset), qty in checkpoints[year].items() if asset == "EUR"), Decimal(0))
        investments = Decimal(0)
        for (acc, asset), qty in checkpoints[year].items():
            if asset != "EUR" and qty != 0:
                investments += qty * (latest_price(series, asset, date) or Decimal(0))
        got = networth.get(date)
        ok = got is not None and abs(Decimal(str(got[0])) - liquidity) < Decimal("0.005") \
            and abs(Decimal(str(got[1])) - investments) < Decimal("0.01")
        check(f"v_networth_monthly {date} == checkpoint value ({liquidity:.2f} + {investments:.2f})", ok, f"view: {got}")

    # 8. Chart views answer and add up: v_monthly income+expense per year == flow EUR legs per year,
    #    v_daily_spend per year == expense legs per year.
    flow_by_year = dict(conn.execute("""
        SELECT CAST(substr(l.date,1,4) AS INTEGER), SUM(l.qty) FROM legs l
        JOIN transactions t ON t.id = l.transaction_id JOIN categories c ON c.id = t.category_id
        WHERE c.kind = 'flow' AND l.asset = 'EUR' GROUP BY 1"""))
    monthly_by_year = dict(conn.execute("""
        SELECT year, round(SUM(total) * 100) FROM v_monthly WHERE kind IN ('income', 'expense') GROUP BY year"""))
    expense_by_year = dict(conn.execute("""
        SELECT CAST(substr(l.date,1,4) AS INTEGER), -SUM(l.qty) FROM legs l
        JOIN transactions t ON t.id = l.transaction_id JOIN categories c ON c.id = t.category_id
        WHERE c.kind = 'flow' AND l.asset = 'EUR' AND l.qty < 0 GROUP BY 1"""))
    daily_by_year = dict(conn.execute("""
        SELECT CAST(substr(date,1,4) AS INTEGER), round(SUM(total) * 100) FROM v_daily_spend GROUP BY 1"""))
    bad = [y for y in flow_by_year if monthly_by_year.get(y) != flow_by_year[y]]
    check(f"v_monthly totals == flow legs ({len(flow_by_year)} years)", not bad, f"years {bad}")
    bad = [y for y in expense_by_year if daily_by_year.get(y) != expense_by_year[y]]
    check(f"v_daily_spend totals == expense legs ({len(expense_by_year)} years)", not bad, f"years {bad}")

    # 9. Referential integrity.
    fk = conn.execute("PRAGMA foreign_key_check").fetchall()
    check("foreign keys consistent", not fk, f"{fk[:5]}")
    return results


def price_series_from(prices):
    series = {}
    for (asset, date), (close, _source) in sorted(prices.items()):
        series.setdefault(asset, []).append((date, close))
    return series


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

def default_db_path():
    env = os.environ.get("BUDGETBASH_DB")
    if env:
        return Path(env).expanduser()
    data_home = Path(os.environ.get("XDG_DATA_HOME", Path.home() / ".local" / "share"))
    return data_home / "budgetbash" / "budget.db"


def backup_existing(db_path):
    backup_dir = db_path.parent / "backups"
    backup_dir.mkdir(parents=True, exist_ok=True)
    stamp = datetime.datetime.now().strftime("%Y%m%d-%H%M%S")
    target = backup_dir / f"{db_path.stem}-{stamp}.db"
    with sqlite3.connect(db_path) as conn:
        conn.execute("VACUUM INTO ?", (str(target),))
    return target


def migrate(data_dir, config_path, db_path, report_path, force=False):
    """Run the whole migration. Returns (passed, results, report_text)."""
    data_dir = Path(data_dir).expanduser()
    db_path = Path(db_path).expanduser()
    report_path = Path(report_path).expanduser()
    if not data_dir.is_dir():
        raise MigrationError(f"data directory {data_dir} not found")
    if db_path.exists() and not force:
        raise MigrationError(f"{db_path} already exists (use --force; a backup is made first)")

    report = Report()
    config = load_config(config_path)
    rows, blank_rows = read_all_rows(data_dir, config, report)
    checkpoints, symbol_class = read_checkpoints(data_dir, config)
    prices, price_stats = read_prices(data_dir, report)
    series = price_series_from(prices)

    plans, dropped = plan_transactions(rows, config, series, report)
    plans += plan_adjustments(plans, checkpoints, report)
    assets = build_assets(config, rows, checkpoints, symbol_class, prices, report)

    report.add("Summary", f"data rows read: {len(rows)} ({blank_rows} blank rows skipped)")
    report.add("Summary", f"transactions: {len(plans)}, legs: {sum(len(p.legs) for p in plans)}")
    report.add("Summary", f"checkpoints: {', '.join(str(y) for y in sorted(checkpoints))} "
                          f"(opening {min(checkpoints)}, closed years {min(checkpoints)}..{max(checkpoints)})")
    report.add("Summary", f"prices: {len(prices)} stored from {price_stats['rows']} rows "
                          f"({price_stats['duplicates']} duplicates, {price_stats['conflicts']} conflicts, "
                          f"{price_stats['skipped']} skipped)")

    db_path.parent.mkdir(parents=True, exist_ok=True)
    tmp_path = db_path.with_name(db_path.name + ".tmp")
    if tmp_path.exists():
        tmp_path.unlink()
    conn = write_database(tmp_path, config, assets, plans, checkpoints, prices)
    results = verify(conn, rows, dropped, checkpoints, prices, config)
    conn.close()

    failed = [r for r in results if not r[1]]
    for name, ok, detail in results:
        report.add("Checks", f"{'PASS' if ok else 'FAIL'}  {name}" + ("" if ok else f"  -> {detail}"))
    passed = not failed

    if passed:
        if db_path.exists():
            backup = backup_existing(db_path)
            report.add("Summary", f"previous database backed up to {backup}")
        os.replace(tmp_path, db_path)
        report.add("Summary", f"database written: {db_path}")
    else:
        failed_path = db_path.with_name(db_path.name + ".failed")
        os.replace(tmp_path, failed_path)
        report.add("Summary", f"NOT written; failed database kept for inspection: {failed_path}")

    summary = (f"MIGRATION: PASS {len(results)} checks, 0 failed" if passed
               else f"MIGRATION: FAIL {len(results)} checks, {len(failed)} failed")
    report_text = report.render() + "\n" + summary + "\n"
    report_path.parent.mkdir(parents=True, exist_ok=True)
    report_path.write_text(report_text)
    return passed, results, report_text


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--data", required=True, help="legacy data directory (contains <Y>/cashflow, <Y>/<Y>_init.json)")
    parser.add_argument("--config", default=str(DEFAULT_CONFIG), help="migration settings (TOML)")
    parser.add_argument("--db", default=None, help="output database (default: $BUDGETBASH_DB or ~/.local/share/budgetbash/budget.db)")
    parser.add_argument("--report", default=None, help="report file (default: next to the database)")
    parser.add_argument("--force", action="store_true", help="replace an existing database (it is backed up first)")
    args = parser.parse_args()

    db_path = Path(args.db).expanduser() if args.db else default_db_path()
    report_path = Path(args.report).expanduser() if args.report else db_path.with_name("migration-report.txt")
    try:
        passed, results, _text = migrate(args.data, args.config, db_path, report_path, args.force)
    except MigrationError as e:
        print(f"ERROR: {e}", file=sys.stderr)
        print("MIGRATION: FAIL 0 checks, 1 failed (stopped before writing)")
        return 2

    for name, ok, detail in results:
        if not ok:
            print(f"FAIL  {name}  -> {detail}")
    print(f"Report: {report_path}")
    print(f"MIGRATION: {'PASS' if passed else 'FAIL'} {len(results)} checks, "
          f"{sum(1 for r in results if not r[1])} failed")
    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
