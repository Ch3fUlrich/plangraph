# Spawner placement shadow

Use `pg-spawnd place --json --readings readings.json` to replay a frozen
resource request. Add `--log decisions.jsonl` to append its decision. The replay
uses the supplied decision clock.

To observe a normal route, supply its resource request at
`placement-shadow/<role>.json` under the spawner state directory. The observer
evaluates the snapshot at route time, adds completed-run measurements and logs
the outcome to `placement-shadow/decisions.jsonl`. It uses the registry memory
floor and fallback policy, reserves memory and CPU on orchestration hosts, and
honors the remote-placement switch. A hook-trust refusal applies to roles that
modify the checkout. Review readiness depends on the capabilities review uses.

The observer makes no reservation and starts no worker. Record a full day of
shadow evidence before any operator-authorized live cutover.
