"""Local keepers must never mistake another listener's health for their own."""
import json
import stat
import sys
from pathlib import Path

import pytest

sys.path.insert(0, str(Path(__file__).parent / "contract"))
import contract_harness as harness
from test_keeper_http_events import (
    test_each_write_extends_the_chain_by_the_documented_rule as check_chain,
)


@pytest.mark.parametrize("retry", [None, "non-200", "oserror"])
def test_local_startup_cannot_connect_to_another_keepers_port(tmp_path, monkeypatch, retry):
    other = harness.start_local(tmp_path / "other")
    keeper = None
    try:
        assert other.get("/v1/health").status == 200
        own = tmp_path / "own"
        own.mkdir()
        ready = own / "ready.json"
        # A stale ready file points at a live keeper whose health would pass.
        ready.write_bytes((tmp_path / "other" / "ready.json").read_bytes())
        real_popen = harness.subprocess.Popen
        launches = []

        def popen(args, **kwargs):
            if args[1:3] == ["-m", "plangraph.keeper.daemon"]:
                assert args[args.index("--port") + 1] == "0"
                assert Path(args[args.index("--ready-file") + 1]) == ready
                # Check before the child can overwrite the stale endpoint.
                assert not ready.exists()
                launches.append(args)
            return real_popen(args, **kwargs)

        real_get = harness.Keeper.get
        health_urls = []

        def get(self, path, *args, **kwargs):
            if self.dir == own and path == "/v1/health":
                assert self.url != other.url
                endpoint = json.loads(ready.read_text(encoding="utf-8"))
                assert self.url == f"http://{endpoint['host']}:{endpoint['port']}"
                health_urls.append(self.url)
                if len(health_urls) == 1:
                    if retry == "oserror":
                        raise OSError("transient startup refusal")
                    if retry == "non-200":
                        return harness.Resp(503, {}, b"")
            return real_get(self, path, *args, **kwargs)

        monkeypatch.setattr(harness.subprocess, "Popen", popen)
        monkeypatch.setattr(harness.Keeper, "get", get)
        keeper = harness.start_local(own)
        assert len(launches) == 1
        assert health_urls and set(health_urls) == {keeper.url}
        if retry is not None:
            assert len(health_urls) >= 2
        check_chain(keeper)
        assert keeper.url != other.url
        endpoint = json.loads(ready.read_text(encoding="utf-8"))
        assert keeper.url == f"http://{endpoint['host']}:{endpoint['port']}"
        assert stat.S_IMODE(ready.stat().st_mode) == 0o600
    finally:
        if keeper is not None:
            keeper.stop()
        other.stop()


def test_local_daemon_starts_cleanly_without_pg_spawnd_or_fleet_error(tmp_path, caplog):
    import logging
    from plangraph import fleet_snapshot
    from plangraph.keeper import api, auth, config as config_mod, db as kdb, snapshot_io
    from plangraph.keeper.store import Store

    db_path = tmp_path / "keeper.db"
    conn = kdb.open_db(db_path, create=True)
    auth.add_principal(conn, "router", "router", [])
    cfg_path = tmp_path / "keeper.json"
    snap_path = tmp_path / "plan.snapshot.json"
    cfg_path.write_text(json.dumps({"db": str(db_path), "snapshot": str(snap_path)}), encoding="utf-8")
    cfg_path.chmod(0o600)
    cfg = config_mod.load_config(cfg_path)
    store = Store(conn, ctx=config_mod.verifier_context(cfg))
    server = api.make_server(store, cfg, host="127.0.0.1", port=0)
    orig = fleet_snapshot._projection_binary
    fleet_snapshot._projection_binary = lambda: (_ for _ in ()).throw(
        RuntimeError(f"{fleet_snapshot.PG_SPAWND_MISSING}: clean container")
    )
    try:
        with caplog.at_level(logging.WARNING):
            snapshot_io.write_snapshot(server, server.system)
        snap = json.loads(snap_path.read_text(encoding="utf-8"))
        assert snap["fleet"] is None
        assert "fleet_error" not in snap
        assert "Fleet snapshot projection failed" not in caplog.text
        assert "Traceback" not in caplog.text
    finally:
        fleet_snapshot._projection_binary = orig
        server.server_close()
        conn.close()
