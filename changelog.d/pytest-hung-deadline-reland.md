Pytest reports HUNG with the failing phase and stack, including xfail and hard
xdist worker timeouts. Linux cleans up test-owned children, including detached
children carrying the test's token. Test-level timeout exemptions require a reason.
Push preflight allows time for the backstop to report, and cold train CLI setup
has its own bounded budget.
