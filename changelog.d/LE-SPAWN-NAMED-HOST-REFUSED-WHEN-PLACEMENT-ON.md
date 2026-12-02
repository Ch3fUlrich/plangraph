Refuse explicit spawn and overflow host names when fleet placement is on
unless routing recorded a matching, unexpired `host_exceptions` row. Preserve
automatic placement and overflow retries.
