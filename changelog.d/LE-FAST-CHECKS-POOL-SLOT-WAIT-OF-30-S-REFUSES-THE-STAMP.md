Fast checks log Cargo pool holders and wait up to `PG_FAST_CHECK_SLOT_WAIT_S`
(default 900 seconds). A slot timeout exits 75 without publishing a receipt.
The native writer records the busy outcome and retries the same head without
starting a writer fix turn.
