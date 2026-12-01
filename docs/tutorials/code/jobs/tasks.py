"""What the application and its worker share: the queue's database, in
the place named queue, and the key that signs each job."""

import hashlib
import hmac
import os
import sqlite3
from pathlib import Path

DATABASE = Path(os.environ["MURU_PLACE_QUEUE"]) / "jobs.db"
KEY = os.environ["JOBS_KEY"].encode()


def connect():
    db = sqlite3.connect(DATABASE, timeout=10, isolation_level=None)
    db.execute("PRAGMA journal_mode = WAL")
    db.execute(
        "CREATE TABLE IF NOT EXISTS jobs (id INTEGER PRIMARY KEY, text TEXT,"
        " signature TEXT, state TEXT DEFAULT 'queued', result TEXT, done_by TEXT)"
    )
    return db


def sign(text):
    return hmac.new(KEY, text.encode(), hashlib.sha256).hexdigest()
