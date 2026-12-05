"""Shared card validation for repository paths and item rosters."""
import re

_DRIVE_RE = re.compile(r"[A-Za-z]:")
MAX_BATCH_KEYS = 50


def valid_item(value):
    return (isinstance(value, str) and len(value) <= 200
            and re.fullmatch(r'[A-Za-z0-9._-]+:[A-Za-z0-9._:-]{1,180}', value) is not None)


def batch_members(card):
    """Return valid roster keys once, in order, or an empty list for an invalid roster."""
    keys = card.get('item_keys') if isinstance(card, dict) else None
    if not isinstance(keys, list) or len(keys) > MAX_BATCH_KEYS:
        return []
    if not all(valid_item(key) for key in keys):
        return []
    return list(dict.fromkeys(keys))


def normalise_path(value: str) -> str | None:
    """Canonicalise separators and dot components without resolving parents."""
    path = value.strip().replace("\\", "/")
    parts = [p for p in path.split("/") if p not in ("", ".")]
    return ("/" if path.startswith("/") else "") + "/".join(parts) or None


def path_problem(name: str, original: str, path: str | None) -> str | None:
    if path is None:
        return f"{name} entry {original!r} is empty after normalisation"
    if path.startswith("/") or _DRIVE_RE.match(path):
        return f"{name} entry {original!r} must be a relative path"
    if ".." in path.split("/"):
        return f"{name} entry {original!r} must not contain '..'"
    return None
