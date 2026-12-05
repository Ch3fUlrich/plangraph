"""Resolve explicit spawn targets before admission or provider rendering."""
from collections.abc import Mapping
import os
from pathlib import Path
import re

from plangraph.planner.legs import launch_model, leg_active, opencode_counterpart
from plangraph.routing_errors import ParameterRefused, SpawnRefused

QUOTA_EXEMPT_ROLES = frozenset({'basic-analysis'})


def effective_leg(leg, card=None, role=None, *, view=None):
    """``leg`` with the request bound of the registry the launch overlay uses; refuses a malformed entry.

    The one door of the spawner paths (service, runner, launch spec) to ``bound_legs``: a read of the
    active provider file per request, so a changed registry is seen by the prompt checks that follow.
    """
    from plangraph.planner.legs import bound_legs
    kept, refused = bound_legs((leg,), view, card, role)
    if refused:
        raise SpawnRefused('request_bound: ' + refused[0][1])
    return kept[0]


def quota_paused(state=None, role=None, leg=None):
    """The usage owner creates quota-pause at USAGE >=95%, unlinks at reset.

    Presence alone is authoritative: no second meter, expiry, or auto-clear.
    Accept a bare role or host/level-prefixed session name with a numeric counter.
    Unknown leg providers cannot bypass a pause.
    """
    role = re.sub(r'-[0-9]+$', '', role or '')
    if any(role == exempt or role.endswith('-' + exempt) for exempt in QUOTA_EXEMPT_ROLES):
        return False
    if leg is not None:
        values = [leg.get(k) if isinstance(leg, Mapping) else getattr(leg, k, None)
                  for k in ('id', 'model')]
        targets = [value for value in values if isinstance(value, str) and value]
        if targets and not any(value.startswith('claude-') for value in targets):
            return False
    if not state:
        state = os.environ.get('PLANGRAPH_SPAWN_STATE') or (
            Path(os.environ.get('XDG_STATE_HOME') or Path.home() / '.local/state') / 'plangraph')
    try:
        os.lstat(Path(state) / 'quota-pause')  # Unlike lexists, preserves read errors.
    except FileNotFoundError:
        return False
    except (OSError, ValueError):
        return True
    return True


def strict_pin(no_fallthrough, leg_only, *, pinned):
    """``--leg-only`` keeps a pinned spawn on its one leg, as ``no_fallthrough`` does: without it a
    pin keeps the route's other eligible legs as fallthrough behind a dead pinned leg."""
    if leg_only and not pinned:
        raise ParameterRefused('--leg-only needs --leg or --model')
    return bool(no_fallthrough or leg_only)


def admit_leg(leg):
    """An override cannot enable a disabled leg, regardless of override_reason."""
    from plangraph.retired_models import check_retired
    if leg is not None:
        check_retired(vars(leg))
    if leg is not None and not leg_active(leg):
        raise SpawnRefused('leg disabled: ' + leg.id + ': ' + (leg.disabled or 'expired')
                           + '; override cannot enable a disabled leg')


def resolve_target(target, *, chosen=None):
    """Resolve and admit a target; override cannot enable a disabled leg."""
    from plangraph.retired_models import check_retired
    check_retired(target)
    from plangraph.planner.legs import EXPLICIT_LEGS, spawnable_legs
    SPAWNABLE_LEGS = spawnable_legs()   # call time: callers rebind DEFAULT_LEGS
    if chosen is not None and target != chosen.model:
        raise SpawnRefused('model and leg disagree')
    admit_leg(chosen)
    # Bare Mimo spellings are explicitly refused, even when also a leg id.
    if target.startswith('mimo-'):
        from plangraph.planner.routing import validate_model
        validate_model(target)
    leg = chosen or next((l for l in SPAWNABLE_LEGS if l.id == target or l.model == target), None)
    if leg is None and target.startswith('agy/'):
        # The catalog spells agy models "agy/<model>"; an agy leg holds the bare
        # model the agy CLI takes (leg_probe/measured_down add the same prefix).
        # Prefer the explicit effort leg even if a routed leg also serves review.
        # An orchestrate-only alias must not shadow a routed seat for that model.
        same = [l for l in SPAWNABLE_LEGS if l.harness == 'agy'
                and l.model == target[len('agy/'):] and l.roles != ('orchestrate',)]
        leg = next((l for l in same if l in EXPLICIT_LEGS), same[0] if same else None)
    if leg is None:
        from .resolver import get_catalog_models, catalog_row_admitted
        row = next((r for r in get_catalog_models()
                    if target in (r.get('combos') or []) and catalog_row_admitted(r)), None)
        if row is not None:
            target = row['id']
            leg = next((l for l in SPAWNABLE_LEGS if l.model == target), None)
            if leg is not None and leg.harness == 'codex' and row.get('harness') == 'opencode':
                leg = opencode_counterpart(leg) or leg
    if leg is not None:
        admit_leg(leg)
        target = leg.model
    return target, leg


def resolve_launch_target(target, *, chosen=None, client=None):
    """Resolve the local harness for a direct launch, respecting a pinned client."""
    if chosen is not None:
        return resolve_target(target, chosen=chosen)
    if client is not None:
        # A model served by two legs (claude-sonnet-5-5-high on claude and on agy): the leg of the
        # pinned client's harness is admitted instead of the first match, which may be disabled.
        from plangraph.planner.legs import spawnable_legs
        named = [l for l in spawnable_legs() if target in (l.id, l.model)]
        own = next((l for l in named if l.harness == client), None)
        if len(named) > 1 and own is not None:
            return resolve_target(own.model, chosen=own)
    model, leg = resolve_target(target)
    if leg is None or leg.family != 'gpt' or leg.harness != 'codex':
        return model, leg
    from plangraph.planner.legs import own_harness_enabled, resolve_harness
    if client == 'opencode':
        # Reuse the registered counterpart. An explicit pin is not a missing-client fallback.
        counterpart = opencode_counterpart(leg)
        if counterpart is not None:
            return counterpart.model, counterpart
        return model, leg
    if client is not None or not own_harness_enabled():
        return model, leg
    choice = resolve_harness(leg)
    if choice.leg is None:
        raise SpawnRefused('client_missing: ' + leg.id)
    return choice.leg.model, choice.leg
