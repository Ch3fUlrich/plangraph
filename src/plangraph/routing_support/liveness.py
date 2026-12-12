"""Shared route exclusion predicate for quota and liveness evidence."""
import time


def _limited_until(state):
    reset = (state.get('evidence') or {}).get('reset_at')
    if state['state'] == 'limited' and reset:
        return 'limited_until ' + time.strftime('%Y-%m-%dT%H:%M:%SZ', time.gmtime(reset))


def agy_limit_reason(model, state):
    if model.startswith(('agy:', 'agy/')):
        return _limited_until(state)


def codex_limit_reason(leg, state):
    """A recorded Codex usage-limit reply keeps its reset time in the route's skip reason."""
    if getattr(leg, 'harness', None) == 'codex':
        return _limited_until(state)


def unavailable(state):
    # Of the unknown states only a stale provider row is a recorded exclusion; a failed or
    # missing read stays launchable as before.
    return state['state'] in ('limited', 'down', 'expired') or (
        state['state'] == 'unknown' and state.get('reason') == 'stale')


def provider_exhausted(skipped):
    """Check whether the remaining eligible capacity is exhausted."""
    reasons = [s['reason'] for s in skipped]
    capacity_reasons = {'limited', 'down', 'expired', 'provider_busy', 'model_unavailable'}
    policy = {'banned_family', 'off_family', 'paused_harness', 'excluded_family',
              'inline_only_needs_diff', 'no_verdict_seat', 'explicit_only',
              'review_route_excluded', 'low_risk_only', 'claude_requires_gpt_and_hydrogen_limits',
              'claude_requires_codex_limited', 'effort_channel', 'stale_row', 'canary_pending'}
    unavailable_legs = {'not_listed', 'provider_inactive', 'unreachable', 'gateway_unreachable', 'stale'}
    exhausted = lambda r: r in capacity_reasons or r.startswith(('quota_until ', 'limited_until '))
    return any(exhausted(r) for r in reasons) and all(
        exhausted(r) or r in policy or r in unavailable_legs or r.startswith(('disabled:', 'needs_', 'missing_key:')) for r in reasons)


def credential_skip_reason(leg) -> str | None:
    """Named skip reason when a leg requires a host credential that is absent."""
    model = getattr(leg, "model", None) or ""
    if model.startswith("meta/"):
        from .host_keys import has_meta_key
        if not has_meta_key():
            return "missing_key: META_API_KEY"
    return None


def read_leg_model(read, leg, model, **scope):
    """Read availability in the selected harness's quota and discovery scope."""
    harness = getattr(leg, "harness", None)
    foreign = harness not in (None, "agy")
    if harness == "codex" or (foreign and model.startswith(("agy:", "agy/"))):
        scope["harness"] = harness
    return read(model, **scope)


def pin_fallthrough(pin, routed_legs):
    """The route's other eligible legs, in route order, behind a hand-picked leg.

    The route already applied the excluded families and leg state; the pin's own model in its own
    harness never runs twice.
    """
    return tuple(leg for leg in routed_legs
                 if leg.id != pin.id and (leg.model, leg.harness) != (pin.model, pin.harness))


def require_available(leg, reader, card):
    """Overrides cannot bypass the same state boundary used by routing."""
    from .leg_state import leg_status
    from .quota_snapshots import skip_reason as quota_skip_reason
    from plangraph.planner.routing import SpawnRefused
    from .leg_state import leg_key as key
    if cred_reason := credential_skip_reason(leg):
        raise SpawnRefused(f'{cred_reason}: {leg.id}')
    read = getattr(reader, 'leg_status', reader) or leg_status
    model = key(leg)
    state = read_leg_model(read, leg, model, account=card.get('account'), combo=card.get('combo'))
    if unavailable(state):
        reason = quota_skip_reason(state)
        if reason is None and getattr(leg, "harness", None) == "agy":
            reason = agy_limit_reason(model, state)
        raise SpawnRefused((reason or 'leg ' + (state.get('reason') or state['state'])) + ': ' + leg.id)
