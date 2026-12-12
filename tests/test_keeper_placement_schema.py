"""C2 storage checks use only fixture-owned SQLite keeper files."""
import hashlib
import json
from pathlib import Path
import re
import sqlite3

import pytest

from plangraph.keeper import db, schema, schema_guards
from plangraph.keeper.placement_rules_schema import SQLITE


def test_migration_gates_under_c2():
    doc = (Path(__file__).resolve().parents[1] / 'docs/placement-rules.md').read_text()
    parent = None
    for line in doc.splitlines():
        if line.startswith('## '):
            parent = line
        if line.startswith('### Migration-gates:'):
            assert parent == '## C2 existing-keeper SQLite storage (D5)'
            break
    else:
        pytest.fail('missing C2 migration gates')


def test_no_seed_override_rows(tmp_path):
    path = tmp_path / 'keeper.db'
    for create in [True, False]:
        conn = db.open_db(path, create=create)
        for table in ['placement_rule_revision', 'placement_rule_values', 'placement_rule_audit']:
            assert conn.execute(f'SELECT count(*) FROM {table}').fetchone()[0] == 0
        conn.close()
    assert {p.name for p in tmp_path.iterdir()} == {'keeper.db'}
