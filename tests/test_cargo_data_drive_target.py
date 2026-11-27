"""A host with a data drive points every launcher at it by one setting (LE-DELL-DISK-EMERGENCY-SIXTH-TARGET-ON-ROOT)."""
import json
import os
import sys
from pathlib import Path
from types import SimpleNamespace

import pytest

from plangraph.spawner import host_ready as h
from plangraph.spawner import host_ready_source as source


def test_spawner_resolves_the_configured_target_and_never_creates_the_home_cache(tmp_path, monkeypatch):
    home, data = tmp_path / "home", tmp_path / "data" / "cargo-target"
    home.mkdir()
    monkeypatch.setenv("HOME", str(home))
    monkeypatch.setenv("PLANGRAPH_CARGO_TARGET_DIR", str(data))
    assert h.shared_cargo_target() == data
    env = h.cargo_child_env({"PATH": "/usr/bin"})
    assert env["CARGO_TARGET_DIR"] == str(data)
    if sys.platform.startswith("linux"):
        lease = h.cargo_lease()
        lease.close()
        assert (tmp_path / "data" / "cargo-target.plangraph-lock").exists()
    assert not (home / ".cache").exists()


def test_unset_setting_keeps_the_default_under_home(tmp_path, monkeypatch):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.delenv("PLANGRAPH_CARGO_TARGET_DIR", raising=False)
    assert h.shared_cargo_target() == tmp_path / ".cache/plangraph/cargo-target"


@pytest.mark.parametrize("value", ["~/data/target", "/mnt/data/cargo"])
def test_home_expansion_and_absolute_values(tmp_path, monkeypatch, value):
    monkeypatch.setenv("HOME", str(tmp_path))
    monkeypatch.setenv("PLANGRAPH_CARGO_TARGET_DIR", value)
    expected = tmp_path / "data/target" if value.startswith("~") else __import__("pathlib").Path(value)
    assert h.shared_cargo_target() == expected


def mounted_placement(mount):
    stat = mount.stat()
    return dict(schema=1, primary=str(mount / 'plangraph/cargo-target'), mount=str(mount),
                device=stat.st_dev, inode=stat.st_ino, free_bytes=30 << 30,
                total_bytes=100 << 30, samples=[], skipped=[dict(mount='/mnt/offline', reason='work mount unavailable')])


@pytest.mark.skipif(os.name == 'nt', reason='fixture uses a symlink to an executable')
def test_cargo_checks_use_bridge_from_their_leased_slot(tmp_path, monkeypatch):
    from plangraph import fleet_snapshot

    expected = tmp_path / 'pg-spawnd'
    expected.symlink_to(sys.executable)
    monkeypatch.setenv('CARGO_MANIFEST_DIR', str(tmp_path / 'checkout/rust/pg-spawnd'))
    monkeypatch.setenv('PG_JAIL_BIN', str(tmp_path / 'pg-jail'))
    monkeypatch.setattr(fleet_snapshot, '_projection_binary', lambda: '/fixture/installed/pg-spawnd')
    assert source.build_target_binary() == str(expected)
    expected.unlink()
    assert source.build_target_binary() == '/fixture/installed/pg-spawnd'


@pytest.mark.skipif(not sys.platform.startswith('linux'), reason='mounted targets use Linux descriptors')
@pytest.mark.parametrize('reclaim', [False, True])
@pytest.mark.parametrize('replacement', ['directory', 'symlink'])
def test_lost_pin_refuses_before_any_lease_or_reclaim(tmp_path, monkeypatch, reclaim, replacement):
    mount = tmp_path / 'mount'
    mount.mkdir()
    pin = mounted_placement(mount)
    mount.rename(tmp_path / 'previous')
    outside = tmp_path / 'outside'
    outside.mkdir()
    if replacement == 'directory':
        mount.mkdir()
    else:
        mount.symlink_to(outside, target_is_directory=True)
    reason = f'disk_low: pinned work mount unavailable: {mount}'
    def bridge(*_, **__):
        return SimpleNamespace(returncode=2, stdout='', stderr=reason + '\n')
    monkeypatch.setattr(source, 'build_target_binary', lambda: 'fixture-spawnd', raising=False)
    monkeypatch.setattr(source.subprocess, 'run', bridge)
    monkeypatch.setattr(h, 'cargo_build', lambda: pin, raising=False)
    monkeypatch.setattr(h, 'prune_cli_tests', lambda *_: pytest.fail('pruned on lost mount'))
    target = Path(pin['primary'])
    with pytest.raises(OSError) as error:
        if reclaim:
            h.reclaim_cargo_target(target, 0, tmp_path / 'checkout', wait=0)
        else:
            h._cargo_lease_for(target).close()
    assert str(error.value) == reason
    assert not (mount / 'plangraph').exists()
    assert list(outside.iterdir()) == []


@pytest.mark.skipif(not sys.platform.startswith('linux'), reason='mounted targets use Linux descriptors')
def test_rust_placement_keeps_named_skips_and_leases_supplied_target(tmp_path, monkeypatch):
    mount = tmp_path / 'mount disk'
    mount.mkdir()
    pin = mounted_placement(mount)
    replies = []
    def bridge(argv, **kwargs):
        replies.append(argv)
        assert kwargs['timeout'] > 0
        return SimpleNamespace(returncode=0, stdout=json.dumps(pin) + '\n', stderr='')
    monkeypatch.setattr(source, 'build_target_binary', lambda: 'fixture-spawnd')
    monkeypatch.setattr(source.subprocess, 'run', bridge)
    assert h.cargo_build()['skipped'] == pin['skipped']
    monkeypatch.setattr(h, 'cargo_build', lambda: pin)
    target = mount / 'plangraph/cargo-target-pool/slot-1'
    target.mkdir(parents=True)
    h.reclaim_cargo_target(target, 0, tmp_path / 'checkout', wait=0)
    assert not target.exists()
    assert (target.parent / 'slot-1.plangraph-lock').is_file()
    assert not (target.parent.parent / 'cargo-target.plangraph-lock').exists()
    assert replies[0][-1] == 'build-target' and all(cmd[-1] == '--pin' for cmd in replies[1:])
