# LE-FIX-ROUND-MINUTES-ARE-WAITS-ON-TESTS-NO-TELEMETRY

- plan_source. Keeper `plangraph:LE-FIX-ROUND-MINUTES-ARE-WAITS-ON-TESTS-NO-TELEMETRY` from the supplied snapshot, verbatim digest UTF-8 SHA-256 `83765df85f3e703b103d0e8069aa3b9dd02c8aa3212d0ec39e33648abcb4bdc3`. Router-data `125fda33346495bf475fffdbcfb23eaf5be9b849`, `router/docs/decisions-log.md:259` (D-6911) and `:256` (D-6914). Main merge `3cee3fe05e3c28eda5b374128dea3cfd278cb041` contains timing source `3b5b48903bffb7b0040902eb28ff3ac2393c59ef`. The CI head is `7010ce1c76c25a6433abfef76488d7401a656809`, run 45591011901.
- base commit. `ed105212a98acee19c69b139adee767021a84e7a`.
- card SHA-256. `51e5e3b0892906f9153bd02ec65615ffd102f0f0e540f9adaf536554cb1ac82e`.
- tree SHA-256. `ef62048283c4cb59ed9da99bf93951964641f292431f3ef09135027979c80bf2`.
- evidence_after_deploy. Use an approved, read-only post-deploy inventory and watchdog journal from the workstation and the build server named in the supplied item. Bind installed binary digests and source heads, the same UTC date, run/session and round IDs, and the specific naturally occurring stop event. Both hosts must exercise the timing path with zero skipped checks. Missing data leaves the acceptance open.

## Objective

Verify the shipped fix-round timing and watchdog against one complete day of qualified writer evidence on both incident hosts.

## Decision sources

- This item shipped with PR 1304. The keeper readback still reports open. D-6911 records a full green CI head and D-6914 authorizes deploy with an exact main-CI condition, explicitly leaving a real wait action to be observed. The missing work is evidence. Use one UTC day and the authoritative host-local writer launches/session transcripts and native records to inventory completed rounds independently of the telemetry rows (`rust/pg-spawnd/src/session/round_cli.rs::run`, `round_native.rs::rows`).
- Join each round on host, session/run and round identity, with start/end and binary/source provenance. Count only rounds ending in the declared window. Retain ongoing/out-of-window rounds as exclusions with counts. Record the date, inventory command, query outputs/digests, host aliases, exact revision and exit status. A zero denominator, unreadable inventory or silent skip is a failed evidence window.
- For the stop use the real `round-wait-stopped` event and the matching recorded action and accepted-signal phase for the same owner and wait episode, with a bounded scrubbed command excerpt. An elapsed wait alone cannot witness an action (`rust/pg-spawnd/src/session/round_cli.rs::event`, `round_watch.rs::finish`).

## State and ownership

- On each host take a read-only, synchronized copy of the source inventory, private `round-telemetry/rows.jsonl` and matching action/journal evidence. Keep raw artifacts in the authorized evidence store with digests, exact binaries, run IDs and timestamps. The writer publishes only the scrubbed report and stable artifact identifiers. Do not run an acting watchdog tick or synthetic stop on a real writer (`round_cli.rs::main`, `round_store.rs::upsert`).

## Call paths

- Daily digest uses the existing `pg-spawnd round-watch --state DIR --digest` against a staged copy containing only the joined window's rows. Report the median and share per cause for each host, recomputed from the same matched rows. Collect actual action via the scheduled tick referenced in `src/plangraph/spawner/stall_watchdog.py:356`. The report carries one sanitized watchdog log line and an exact artifact reference (`round_time.rs::RoundRow::to_json`, `round_store.rs::digest`).

## Reuse

- Use the existing reader, attribution categories, native stage intervals and digest. The fixture cases already shipped and remain read-only. Follow the historical evidence pattern in `docs/evidence/LE-PROBE-BUDGET-POST-LANDING-EVIDENCE.md`.

## Tests

- `twenty_minute_wait_on_a_background_test_is_booked_once_as_wait_test` and `a_round_of_only_edits_books_no_wait` drive the recorded transcript reader. `the_scheduled_pass_ends_one_task_blocks_the_second_wait_and_ends_the_session_after_delivery` drives the scheduled command ports. These tests already pass on the landing path. This spec's primary check fails at the bound base because the day-level evidence report is absent.
- Set `ROUND_FROM_MS` and `ROUND_TO_MS` to the UTC day boundaries. The writer supplies the captured inputs for `check_cmd`. The reviewer independently recaptures or verifies their provenance and supplies the inputs again for `heldout_check`. `ROUND_INVENTORY` is a JSON array from host writer launches, `ROUND_ROWS` is the staged stream of actual JSONL rows and `ROUND_ACTIONS` is a JSON array joining journal and accepted-signal receipts. `ROUND_HOSTS` is a two-entry array with exactly `host`, `source_head`, `binary_sha256`, `inventory_command`, `inventory_exit`, `skipped_checks` and `excluded_rounds`. `ROUND_HASHES` is a checksum manifest listing all four inputs, the two verified binaries and the underlying journal, action and host captures. The action join includes host, session, round key, rule, measured wait, wait-call and signal-wait-call identity and accepted-signal flag. Include `at_ms`, a bounded sanitized `journal_line` and its `journal_sha256`, plus `action_sha256` for the raw action. Report one exact entry from that independently joined array. Compare each saved host digest to `pg-spawnd round-watch --state DIR --digest` on the staged rows. Negative controls reject a placeholder, omitted host, altered day or digest, dropped or duplicate round, forged action and changed report totals. Review r1 ROUND-REPORT applied.

## Non-goals

- The code, watchdog limits, signal policy, deployment process and keeper state are outside the write set.

## Acceptance

1. Run the card's `check_cmd` with the captured evidence. It checks all artifact hashes, extracts the verifier below and validates the published report before running the three named existing fixtures. The missing report fails this command at base.
2. Run `heldout_check` with independently corroborated captures. It reads the same published Markdown and refuses an absent or malformed evidence block, an identity mismatch or unmet evidence. The verifier lives in this spec outside the report writer's write set.

The report contains exactly one fenced `json round-evidence` block. Set `utc_date`, `from_ms` and `to_ms` to the UTC window. Key `input_sha256` by `inventory`, `rows`, `actions` and `hosts`. Include both host objects sorted by `host`, enriched with `rounds`, `median_round_min` and `share_pct`. Include the independently corroborated `stop` record. Derive the median and rounded cause shares as in `rust/pg-spawnd/src/session/round_store.rs::digest`.

### Protected report verification

```python round-verify
import hashlib
import json
import os
import re
import sys
from datetime import datetime, timezone
from math import floor
from pathlib import Path
from statistics import median

CAUSES = set(("model_wait model_write test build gate tool_other wait_test wait_build "
              "wait_gate wait_other wait_sleep harness native_turn review push between_rounds unknown").split())


def require(valid, message):
    if not valid:
        raise ValueError(message)


def read(name):
    return Path(os.environ[name]).read_bytes()


def digest(value):
    return hashlib.sha256(value).hexdigest()


def is_sha(value, size=64):
    return isinstance(value, str) and bool(re.fullmatch(f"[0-9a-f]{{{size}}}", value))


def identity(row):
    return tuple(row[field] for field in ("host", "session", "round_key", "started_ms", "ended_ms"))


def nonnegative(value):
    return type(value) is int and value >= 0


def one_decimal(value):
    return floor(value * 10 + 0.5) / 10


def verify():
    report_file = Path(sys.argv[1])
    blocks = re.findall(r"^\x60{3}json round-evidence\n(.*?)^\x60{3}[ \t]*$", report_file.read_text(), re.M | re.S)
    require(len(blocks) == 1, "expected one round-evidence block")
    report = json.loads(blocks[0])
    require(type(report) is dict, "report evidence must be an object")
    start, end = (int(os.environ[key]) for key in ("ROUND_FROM_MS", "ROUND_TO_MS"))
    require(start % 86400000 == 0 and end - start == 86400000, "expected one UTC day")
    utc_date = datetime.fromtimestamp(start / 1000, timezone.utc).date().isoformat()

    blobs = {key: read(f"ROUND_{key.upper()}") for key in ("inventory", "rows", "actions", "hosts")}
    manifest = set(read("ROUND_HASHES").decode().splitlines())
    verified_digests = {line.split()[0] for line in manifest if line.split()}
    input_hashes = {key: digest(content) for key, content in blobs.items()}
    require(set(input_hashes.values()) <= verified_digests, "input digest missing from manifest")
    inventory, actions, hosts = (json.loads(blobs[key]) for key in ("inventory", "actions", "hosts"))
    rows = [json.loads(line) for line in blobs["rows"].splitlines() if line.strip()]
    require(type(inventory) is list and type(actions) is list and type(hosts) is list, "invalid capture layout")
    host_ids = {entry["host"] for entry in hosts}
    require(len(hosts) == len(host_ids) == 2 and {row["host"] for row in rows} == host_ids,
            "both independently inventoried hosts must have rounds")
    require(sorted(map(identity, inventory)) == sorted(map(identity, rows)), "round inventory mismatch")
    keys = {(row["host"], row["session"], row["round_key"]) for row in rows}
    require(len(keys) == len(rows), "duplicate round")
    for row in rows:
        causes = row["causes"]
        require(all(isinstance(value, str) and value.strip() for value in identity(row)[:3])
                and all(nonnegative(row[field]) for field in ("started_ms", "ended_ms", "wall_ms"))
                and row["started_ms"] <= row["ended_ms"]
                and start <= row["ended_ms"] < end, "round outside the declared day or invalid identity")
        require(set(causes) == CAUSES and all(map(nonnegative, causes.values()))
                and row["wall_ms"] == sum(causes.values()) - causes["between_rounds"], "invalid cause totals")

    summaries = []
    for host in sorted(hosts, key=lambda entry: entry["host"]):
        require(is_sha(host["source_head"], 40) and is_sha(host["binary_sha256"])
                and host["binary_sha256"] in verified_digests
                and isinstance(host["inventory_command"], str) and host["inventory_command"].strip()
                and nonnegative(host["inventory_exit"]) and host["inventory_exit"] == 0
                and nonnegative(host["skipped_checks"]) and host["skipped_checks"] == 0
                and nonnegative(host["excluded_rounds"]), "invalid host provenance or missing coverage")
        matched = [row for row in rows if row["host"] == host["host"]]
        totals = {cause: sum(row["causes"][cause] for row in matched) for cause in CAUSES}
        total = sum(totals.values())
        require(total > 0, "zero host digest denominator")
        summaries.append({**host, "rounds": len(matched),
                          "median_round_min": one_decimal(median(row["wall_ms"] for row in matched) / 60000),
                          "share_pct": {cause: one_decimal(value * 100 / total) for cause, value in totals.items()}})

    stop = report["stop"]
    require(stop in actions and stop["rule"] == "round-wait-stopped" and stop["accepted_signal"] is True
            and nonnegative(stop["waited_ms"]) and stop["waited_ms"] > 900000
            and isinstance(stop["wait_call"], str) and stop["wait_call"].strip()
            and stop["wait_call"] == stop["signal_wait_call"]
            and nonnegative(stop["at_ms"]) and start <= stop["at_ms"] < end
            and isinstance(stop["journal_line"], str) and len(stop["journal_line"]) <= 512
            and "round-wait-stopped" in stop["journal_line"] and "\n" not in stop["journal_line"]
            and all(is_sha(stop[key]) and stop[key] in verified_digests
                    for key in ("journal_sha256", "action_sha256")), "unverified watchdog stop")
    require(any((row["host"], row["session"], row["round_key"]) ==
                (stop["host"], stop["session"], stop["round_key"])
                and row["started_ms"] <= stop["at_ms"] <= row["ended_ms"] for row in rows),
            "watchdog stop is outside its matched round")
    expected = {"utc_date": utc_date, "from_ms": start, "to_ms": end,
                "input_sha256": input_hashes, "hosts": summaries, "stop": stop}
    require(json.dumps(report, sort_keys=True) == json.dumps(expected, sort_keys=True),
            "published report differs from the verified captures")
    print(f"round evidence: {utc_date}, {len(rows)} joined rounds on two hosts, verified stop")


try:
    verify()
except (KeyError, TypeError, ValueError, OSError) as error:
    raise SystemExit(f"round evidence: {error}")
```
