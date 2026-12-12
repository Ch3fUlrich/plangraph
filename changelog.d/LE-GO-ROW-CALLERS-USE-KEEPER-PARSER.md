Fixed `pg go-row check` and `plangraph land-train finish` to ignore legacy bare
Plan-Item trailers with a project-qualified twin and name the commit when a bare
trailer lacks a twin. The batch tooling shares the Keeper's normalization.
