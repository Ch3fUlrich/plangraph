The Rust review seat pool records the Git HEAD it verifies after a run. A dirty or moved seat fails verification and resets to the leased revision. Reuse starts with a clean, detached checkout pinned to the next requested revision.

no deploy needed: The Rust seat pool has no live production caller.
