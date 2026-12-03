"""Resolved review-slot metadata and fail-closed response-side evidence publication."""
import asyncio
import json
import re
from dataclasses import replace
from pathlib import Path

from plangraph.review.verdict import has_files_read, judge
from .private_io import atomic_write_private


def publish(directory, record, job):
    """Publish evidence last; never recover evidence from combined run tails."""
    if record.get('role') != 'review' or record.get('ended') is None:
        return
    if job is None or record.get('job_id') not in (None, job.job_id):
        return  # retries without the owning final job cannot invalidate evidence
    directory = Path(directory)
    if directory.is_symlink():
        raise ValueError('symlink run directory')
    review, evidence = directory / 'review.txt', directory / 'evidence.json'
    def clear():
        evidence.unlink(missing_ok=True)
        review.unlink(missing_ok=True)
    clear()  # unlink entries, never open a stale pair (including symlinks)
    if (job is None or record.get('status') != 'completed' or record.get('exit_code') != 0
            or record.get('job_id') not in (None, job.job_id) or job.status != 'completed'
            or job.exit_code != 0):
        return
    model = getattr(job, 'served_model', None)
    digest = getattr(job, 'prompt_sha256', None)
    finish = getattr(job, 'response_finish_reason', None)
    if (not model or model == 'unwitnessed' or finish not in ('stop', 'end_turn')
            or not isinstance(digest, str) or not re.fullmatch(r'[0-9a-f]{64}', digest)):
        return
    verdict = judge(job.stdout, finish)
    if verdict.verdict is None or verdict.test_gaming == 'missing':
        return
    if verdict.verdict == 'pass' and (verdict.test_gaming != 'no' or not has_files_read(job.stdout)):
        return
    doc = dict(served_model=model, prompt_sha256=digest,
               correlation_id=job.job_id, run_id=record['run_id'],
               witness_kind='response-side', **verdict.to_evidence())
    doc.update(finish_reason=finish)
    try:
        atomic_write_private(review, job.stdout)
        atomic_write_private(evidence, json.dumps(doc, indent=2))
    except BaseException:
        clear()
        raise


def seat_reasons(families, reasons):
    from plangraph.planner.seats import seat_family
    from plangraph.routing_errors import SpawnRefused
    canonical = [seat_family(f) if f is not None else None for f in families]
    filled = [f for f in canonical if f is not None]
    if len(filled) != len(set(filled)):
        raise SpawnRefused('distinct_family_unavailable: duplicate resolved seat family')
    reasons = list(reasons)
    if len(canonical) > 1 and canonical[1] == 'anthropic':
        reasons.append('second review family is anthropic')
    return tuple(dict.fromkeys(reasons))


def reserve_seat_families(plan, writers):
    """Give each canonical spare family, with all its alternates, one owner."""
    from plangraph.planner.seats import seat_family, writer_parts
    from plangraph.routing_errors import SpawnRefused
    seat_families = {seat_family(seat.family) for seat in plan.review_seats}
    if not seat_families or len(seat_families) != len(plan.review_seats):
        raise SpawnRefused('two distinct review families unavailable: missing or duplicate seat family')
    writers = writer_parts(writers)
    if seat_families & writers:
        raise SpawnRefused('distinct_family_unavailable: review seat is a writer family')
    owners = {seat_family(seat.family): i for i, seat in enumerate(plan.review_seats)}
    if "smart_review_weak_pair" in plan.reasons:
        return [[] for _ in plan.review_seats], owners
    if "smart_review_seat" in plan.reasons:
        from plangraph.planner.seats import smart_review_legs

        chosen, = plan.review_seats
        spares = [leg for leg in plan.legs if leg.id != chosen.id and leg.id in smart_review_legs()
                  and seat_family(leg.family) not in writers]
        return [spares], {**owners, **{seat_family(leg.family): 0 for leg in spares}}
    spares, next_slot = [[] for _ in plan.review_seats], 0
    for spare in plan.legs:
        family = seat_family(spare.family)
        if family in writers or family in seat_families:
            continue
        if family not in owners:
            owners[family] = next_slot % len(plan.review_seats)
            next_slot += 1
        spares[owners[family]].append(spare)
    return spares, owners


async def launch_seat_slots(service, plan, writers, group, options):
    """Run each assigned seat using only its owned families."""
    from plangraph.planner.seats import seat_family

    spares, owners = reserve_seat_families(plan, writers)
    coverage = {c['leg']: c for c in plan.seat_coverage}
    slots = [dict(coverage.get(seat.id, {'leg': seat.id}), seat_group=group,
                  family=seat.family, keeper_family=seat_family(seat.family),
                  eligible_families=[family for family, owner in owners.items() if owner == i])
             for i, seat in enumerate(plan.review_seats)]
    runs = await asyncio.gather(*(
        service._spawn(_plan=replace(plan, legs=(seat, *spares[i]), review_seats=(seat,),
                                     seat_coverage=(slots[i],)), **options)
        for i, seat in enumerate(plan.review_seats)), return_exceptions=True)
    return [service.save_refusal(run, options['role'], card=options['card'], seat_leg=seat.id,
                                 plan={'seat_coverage': [slots[i]]})
            if isinstance(run, Exception) else run
            for i, (seat, run) in enumerate(zip(plan.review_seats, runs))]


def bounded_review_stop(status, exit_code, reason, events, survivors, answer):
    """A spent seat may switch families after its process group has exited."""
    from plangraph.review.verdict import parse_verdict
    from .exit_outcome import LOCAL_FAULTS, TERMINAL_REASONS

    protected = (set(TERMINAL_REASONS) - {'stuck'}) | set(LOCAL_FAULTS) | {'kill_incomplete', 'model_refusal'}
    return (not survivors and reason not in protected
            and not any(event.get('event') in protected for event in events)
            and parse_verdict(answer) not in ('fix', 'halt')
            and (status in ('timeout', 'timed_out', 'stalled')
                 or status == 'failed' and (exit_code == 124 or reason in ('max_time', 'max_s', 'timeout', 'stalled'))))


def weak_pair_after_smart(plan, run):
    """Reuse the weak route only after all permitted smart attempts end without a verdict."""
    from plangraph.planner.seats import complete_weak_review_pair
    from plangraph.review.verdict import parse_verdict
    from .exit_outcome import LOCAL_FAULTS, TERMINAL_REASONS

    if "smart_review_seat" not in plan.reasons or not isinstance(run, dict) or run.get('survivors'):
        return None
    status, reason = run.get('status'), run.get('reason')
    last = next((a for a in reversed(run.get('attempts', ())) if a.get('status') != 'skipped'), {})
    answer = last.get('stdout_tail', '')
    if parse_verdict(answer) in ('fix', 'halt'):
        return None
    if not bounded_review_stop(status, run.get('exit_code'), reason, run.get('events', ()),
                               run.get('survivors'), answer):
        if status not in ('failed', 'refused') or reason in (
                *TERMINAL_REASONS, *LOCAL_FAULTS, 'kill_incomplete', 'model_refusal'):
            return None
    if pair := complete_weak_review_pair(plan.legs):
        covers = plan.seat_coverage[0]['covers']
        return replace(plan, review_seats=pair, legs=pair,
                       reasons=tuple("smart_review_weak_pair" if r == "smart_review_seat" else r
                                     for r in plan.reasons),
                       seat_coverage=tuple(dict(leg=leg.id, covers=covers) for leg in pair))
    return None


def publish_seat_group(service, group, runs, *, replaced_run=None, pending_replacement=False):
    records = [run for run in runs if not isinstance(run, BaseException)]
    sync_seat_group(records, service._save)
    resolved = [run['plan']['seat_coverage'][0] for run in records]
    families = [coverage.get('family') for coverage in resolved]
    reasons = service._seat_reasons(families, [row['reason'] for row in resolved if row.get('reason')])
    envelope = dict(seat_group=group, seats=records, seat_coverage=resolved, reasons=list(reasons))
    if replaced_run:
        envelope['replaced_run'] = replaced_run
    if pending_replacement:
        envelope['pending_replacement'] = True
    service._save_seat_group(envelope)
    for run in runs:
        if isinstance(run, BaseException):
            raise run
    return envelope


def refresh_seat_group(service, envelope):
    """Replace a detached handshake with the same group's finalized receipt."""
    group = envelope.get('seat_group', '')
    if (not envelope.get('pending_replacement') or not isinstance(group, str)
            or not re.fullmatch(r'seats-[0-9a-f]{32}', group)):
        return
    try:
        path = service.state / 'seat-groups' / (group + '.json')
        receipt = json.loads(path.read_text(encoding='utf-8'))
        if receipt['seat_group'] != group or receipt.get('pending_replacement'):
            return
        primary = envelope['seats'][0]['run_id']
        replaced = receipt.get('replaced_run')
        runs = receipt['runs']
        if (replaced is None and runs != [primary]) or (replaced is not None
                and (replaced != primary or len(runs) != 2 or len(set(runs)) != 2 or primary in runs)):
            return
        seats = [service.result(run_id) for run_id in runs]
        if any(seat.get('run_id') != run_id or seat['plan']['seat_coverage'][0]['seat_group'] != group
               for run_id, seat in zip(runs, seats)):
            return
        envelope.update(seats=seats, seat_coverage=receipt['seat_coverage'], reasons=receipt['reasons'])
        if replaced:
            envelope['replaced_run'] = replaced
    except (OSError, KeyError, TypeError, ValueError, IndexError):
        return
    envelope.pop('pending_replacement', None)


async def finish_smart_group(service, plan, writers, envelope, options, task=None):
    """Keep fallback owned by the task the detached supervisor already waits for."""
    first, = envelope['seats']
    if task is not None:
        await asyncio.shield(task)
        first = service.result(first['run_id'])
    if fallback := weak_pair_after_smart(plan, first):
        from .base_fresh import ADMISSION_STARTED

        group = envelope['seat_group']
        token = ADMISSION_STARTED.set(None)
        try:
            runs = await launch_seat_slots(service, fallback, writers, group, dict(options, wait_seconds=None))
        finally:
            ADMISSION_STARTED.reset(token)
        envelope.update(publish_seat_group(service, group, runs, replaced_run=first['run_id']))
        first['seat_fallback'] = dict(seat_group=group, runs=[run['run_id'] for run in envelope['seats']])
        service._save(first)
    elif task is not None:
        envelope.update(publish_seat_group(service, envelope['seat_group'], [first]))
    envelope.pop('pending_replacement', None)

def restrict_seat_plan(plan, slot, tried):
    """Re-route only within this slot's reservation; name its next actual leg."""
    from dataclasses import replace
    from plangraph.planner.seats import seat_family
    allowed = {leg.id for leg in slot.legs}
    legs = tuple(leg for leg in plan.legs if leg.id in allowed)
    chosen = next((leg for leg in legs if leg.id not in tried), None)
    coverage = [dict(row) for row in slot.seat_coverage]
    for row in coverage:
        row.update(leg=chosen.id if chosen else None, family=chosen.family if chosen else None,
                   keeper_family=seat_family(chosen.family) if chosen else None)
    return replace(plan, legs=legs, review_seats=(chosen,) if chosen else (), seat_coverage=tuple(coverage))


def sync_seat(record, held_families=()):
    """Keep the slot's audit metadata tied to the resolved leg on every save."""
    from plangraph.planner.seats import seat_family
    plan = record.get('plan') or {}
    own = [row for row in plan.get('seat_coverage') or []
           if isinstance(row, dict) and row.get('seat_group')]
    if len(own) != 1:
        return
    chosen = record.get('chosen_leg')
    if chosen and len(plan.get('seat_coverage') or []) != 1 and own[0].get('leg') != chosen['id']:
        return  # a mixed plan's non-seat leg cannot resolve its seat slot
    if chosen:
        family = seat_family(chosen['family'])
        eligible = own[0].get('eligible_families')
        if family in held_families or (eligible is not None and family not in eligible):
            import time
            reason = 'distinct_family_unavailable: duplicate or unreserved resolved seat family'
            record.update(chosen_leg=None, status='refused', refusal='SpawnRefused', exit_code=2,
                          error=reason, ended=record.get('ended') or time.time())
            own[0]['reason'] = reason
            chosen = None
    if chosen:
        plan['review_seats'] = [dict(chosen)]
        own[0].update(leg=chosen['id'], family=chosen['family'],
                      keeper_family=seat_family(chosen['family']))
        own[0].pop('reason', None)
    elif record.get('ended') is not None:
        plan['review_seats'] = []
        detail = '; '.join(dict.fromkeys(a['skip_reason'] for a in record.get('attempts', [])
                                        if a.get('skip_reason')))
        status = record.get('status')
        attempts = record.get('attempts') or ()
        exhausted = bool(attempts) and all(
            a.get('status') == 'skipped' or a.get('provider_response') for a in attempts)
        if status == 'cancelled' or (status == 'failed' and not exhausted):
            reason = record.get('reason') or record.get('error') or detail or status
        else:
            reason = 'distinct_family_unavailable: no eligible leg of a family not held by another seat'
            reason += ': ' + (detail or record.get('error') or 'no leg launched')
            reason = own[0].get('reason') or reason
            if status not in ('failed', 'refused'):
                record['error'] = reason
        own[0].update(family=None, keeper_family=None, reason=reason)


def sync_seat_group(records, save):
    """Check resolved identities again before publishing any group coverage."""
    from plangraph.planner.seats import seat_family
    held = set()
    for record in records:
        chosen = record.get('chosen_leg')
        sync_seat(record, held)
        if record.get('chosen_leg'):
            held.add(seat_family(record['chosen_leg']['family']))
        if chosen != record.get('chosen_leg'):
            save(record)
