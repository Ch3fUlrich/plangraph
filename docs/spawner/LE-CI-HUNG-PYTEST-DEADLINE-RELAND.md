# Pytest deadline cleanup on Linux

When a pytest phase exceeds its deadline, pytest reports `HUNG` with the
test, phase, and stack. If the worker cannot handle the alarm, faulthandler
dumps its stacks and the watchdog cleans up test-owned processes before
terminating the worker.

Cleanup checks the PID and recorded start time and uses Linux pidfds to
stop and kill the same process. A detached or reparented child can still be
identified by the per-test `PLANGRAPH_TEST_DEADLINE_ID` it inherited. This
ownership marker survives the test suite's credential scrub.
