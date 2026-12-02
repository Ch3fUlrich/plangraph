# Duplicate repository registrations

`plangraph check` reads the local plan snapshot and the configured repository registrations. It reports usable registrations that share a resolved directory and target ref as `DUPLICATE-REPO <path> <names>`. The JSON output includes `duplicate_repos` with the resolved `path` and the sorted registration `names` for each group. The diagnostic uses the same configured ref fallback as merge-close, where a missing or invalid ref defaults to `main`.

Each valid directory and ref contributes its merged-open scan once. An unusable path or invalid ref contributes no merged-open evidence. Duplicate registrations alone leave the `--strict` exit status at 0. The command does not write to Keeper or edit repository configuration.
