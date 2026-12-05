#!/usr/bin/env python3
"""Add reproducible synthetic receipt events to a migrated SQLite demo database."""
import argparse
import json
import random
import sqlite3
from datetime import datetime, timedelta, timezone
from pathlib import Path

BEIJING = timezone(timedelta(hours=8))
# USD per million tokens. These are synthetic prices, including an intentionally
# free model and one without a price. No endpoint or upstream credential is needed.
CHANNELS = {
    "演示 · 星河": {"atlas-pro": (2, 8, 0.25, 3), "atlas-mini": (1, 4, 0.1, 1.5)},
    "演示 · 云杉": {"atlas-pro": (3, 9, 0.3, 4), "cedar-chat": (1, 5, 0.2, 2)},
    "演示 · 晨曦": {"local-free": (0, 0, 0, 0), "preview-model": None},
}


def seed(db, days, seed_value):
    now = datetime.now(BEIJING)
    now_ms = int(now.timestamp() * 1000)
    midnight = now.replace(hour=0, minute=0, second=0, microsecond=0)
    models = []
    for name, cards in CHANNELS.items():
        row = db.execute("SELECT id FROM upstream_providers WHERE name=? ORDER BY id LIMIT 1", (name,)).fetchone()
        if row:
            provider_id = row[0]
        else:
            provider_id = db.execute("""INSERT INTO upstream_providers
                (name,provider_type,enabled,priority,weight,supports_include_usage,created_at_ms,updated_at_ms)
                VALUES (?,'openai_compatible',0,100,1,1,?,?)""", (name, now_ms, now_ms)).lastrowid
        for model, rates in cards.items():
            price_id = None
            if rates is not None:
                price = db.execute("SELECT id FROM model_prices WHERE active AND provider_id=? AND model_name=?",
                                   (provider_id, model)).fetchone()
                if price:
                    price_id = price[0]
                else:
                    card = {"schema_version": 2, "unit": "usd_per_million_tokens", "tiers": [],
                            "base": dict(zip(("input", "output", "cache_read", "cache_write"), map(str, rates)))}
                    price_id = db.execute("""INSERT INTO model_prices
                        (provider_id,model_name,price_data_json,active,created_at_ms,updated_at_ms)
                        VALUES (?,?,?,1,?,?)""", (provider_id, model, json.dumps(card), now_ms, now_ms)).lastrowid
            models.append((provider_id, model, price_id, rates))

    added = 0
    for offset in range(days):
        start = midnight - timedelta(days=offset)
        date = start.date().isoformat()
        rng = random.Random(f"{seed_value}-{date}")
        first_ms = int(start.timestamp()*1000)
        last_ms = min(first_ms + 86_400_000 - 1, now_ms)
        for i in range(rng.randint(100, 180)):
            provider, model, price, _ = rng.choice(models)
            observed = rng.random() > 0.06
            status = 502 if not observed or rng.random() < 0.02 else 200
            usage = [rng.randint(50, 85_000), rng.randint(5, 4000), rng.randint(0, 90_000), rng.randint(0, 3000)] if observed else [0]*4
            ts = rng.randint(first_ms,last_ms)
            cursor = db.execute("""INSERT INTO stats_events
                (id,time_ms,api_key_id,provider_id,api_format,model,http_status,input_tokens,
                 output_tokens,cache_read_input_tokens,cache_creation_input_tokens,usage_observed,
                 price_version_id,price_tier_index,duration_ms,created_at_ms)
                VALUES (?,?,0,?,'responses',?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(id) DO NOTHING""",
                (f"demo-receipt-{date}-{i}", ts, provider, model, status, *usage, observed,
                 price if observed else None, 0 if observed and price else None, rng.randint(90, 6000), ts))
            added += cursor.rowcount
    return added


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("database", type=Path)
    parser.add_argument("--days", type=int, default=7)
    parser.add_argument("--seed", type=int, default=42)
    args = parser.parse_args()
    if not args.database.is_file() or args.days < 1:
        parser.error("provide a migrated SQLite database and a positive number of days")
    with sqlite3.connect(args.database, timeout=30) as connection:
        connection.execute("BEGIN IMMEDIATE")
        count = seed(connection, args.days, args.seed)
    print(f"Added {count} demo requests across {args.days} Beijing calendar days.")
