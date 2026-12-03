Refuse explicit spawn and overflow host names when fleet placement is on
unless routing recorded a matching, unexpired `host_exceptions` row. Preserve
automatic placement and overflow retries.

Refuse unreadable or malformed fleet policy, share admission with legacy
Python MCP, and resolve the required Rust helper through the standard install
paths. Older helpers give explicit callers an upgrade diagnostic.
