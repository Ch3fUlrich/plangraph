# Fast-checks Cargo pool waits

By default, `plangraph fast-checks` takes an idle check slot or creates a
temporary Cargo target immediately. Set `PG_FAST_CHECK_SLOT_WAIT_S` to a
whole number from 0 to 7200 to opt into waiting for a warm slot. A value of
0 tries once. Contention logs show the slot holders.

Exit 75 means the wait expired before any check ran. The run publishes no
receipt. Callers can retry the same head. Exit 1 still reports a failed run.
