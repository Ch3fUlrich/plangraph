Cargo pool builds now share the host's cores across busy slots, with a two-job
floor and lower process priority on Linux. Host-run uses the same budget on the
executing host and honors explicit caller overrides.
