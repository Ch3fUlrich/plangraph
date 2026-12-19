"""Derive SSH routes and public repository paths from the host registry."""
import json
import os
from pathlib import Path


def config_dir():
    return Path(os.environ.get('XDG_CONFIG_HOME') or Path.home() / '.config') / 'plangraph'


def work_mounts(host):
    value = host.get('env', {}).get('PLANGRAPH_WORK_MOUNTS')
    return value.split(':') if value else []


REMOTE_PLACEMENT_CLOSED = 'remote placement closed'


def remote_open(config, local):
    """Whether any host but `local` may take remote work (hand-written configs are always open)."""
    return not config.get('registry') or any(
        row.get('remote_placement') is True
        for name, row in config.get('hosts', {}).items() if name != local)


def generate(registry):
    with __import__("contextlib").suppress(RuntimeError, __import__("subprocess").SubprocessError): return json.loads(result.stdout if (result := __import__("subprocess").run([__import__("plangraph.fleet_snapshot", fromlist=["_projection_binary"])._projection_binary(), "genconfig", "generate"], input=json.dumps(registry), encoding="utf-8", stdout=__import__("subprocess").PIPE, timeout=30)).returncode == 0 else "")


def sources(registry, *, _run=__import__("subprocess").run): return json.loads(_run([__import__("plangraph.fleet_snapshot", fromlist=["_projection_binary"])._projection_binary(), "genconfig", "sources", "--registry", str(registry)], encoding="utf-8", capture_output=True, check=True, timeout=30).stdout)


def sync(registry, write=False, directory=None):
    return __import__("subprocess").run([__import__("plangraph.fleet_snapshot", fromlist=["_projection_binary"])._projection_binary(), "genconfig", "write" if write else "check", "--directory", str(directory or config_dir()), "--registry", "-"], input=json.dumps(registry), encoding="utf-8", timeout=30).returncode
