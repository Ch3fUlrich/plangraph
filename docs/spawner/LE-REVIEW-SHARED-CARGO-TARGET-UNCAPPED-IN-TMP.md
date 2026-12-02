## Native review Cargo scratch cleanup

The native supervisor owns cleanup of the adapter-created Cargo target under
`launch/<run-id>/plangraph-claude-review-*/cargo-target`. If an attempt reports
surviving processes, the supervisor waits for the process group to be confirmed
empty before trying cleanup. Reclamation requires an exclusive cache lease and
rechecks the target's directory identity and mount boundaries.

The launch adapter's stale-directory sweep skips records that report survivors.
Both that sweep and scratch cleanup after a prompt-size refusal leave the launch
directory in place while a native review Cargo target is still present. This
preserves targets kept by the supervisor's lease, identity, or mount checks.
