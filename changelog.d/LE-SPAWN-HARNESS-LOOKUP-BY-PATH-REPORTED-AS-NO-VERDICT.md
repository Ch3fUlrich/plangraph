Use the spawner's host harness PATH for OpenCode model discovery. Report a missing executable with the harness name and searched PATH.
Share configured harness executable lookup with planning, probes and dispatch. Refuse missing executables in native launch preparation.
Restore user-tool discovery during host bootstrap when the incoming PATH is empty, while preserving an explicitly empty child PATH during lookup.
