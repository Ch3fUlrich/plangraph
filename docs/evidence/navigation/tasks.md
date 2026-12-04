# Navigation benchmark tasks

Return definitions, relationships, and repository-relative line citations.
Report any part you could not verify. The coordinator assigns one task and
one tool arm at a time.

| ID | Task |
| --- | --- |
| Q01 | Find where a feeder claim is released. Trace trait dispatch, held and pending release callers, and the Keeper endpoint that handles the release. |
| Q02 | Trace the fast-check stamp from its path and writer to its review and admission readers. Include any hook consumption and distinguish aliased imports. |
| Q03 | Locate the production review verdict parsers in Rust and Python. Identify adapters, distinct parsers, and the readers that use each. |
| Q04 | Where is a host's concurrent writer limit enforced? Trace the configured cap through policy, admission, placement, and any re-export. |
| Q05 | Follow train settlement to the code that folds landing documentation. Include the invoked command and its implementation. |
| Q06 | Where is the `feeder.off` marker read and how is it propagated? |
| Q07 | Find where Spawner imposes the ordinary review timeout and where it decides to kill a timed-out run. Cover the Python and native Rust paths. |
| Q08 | Find Keeper's landing-stage endpoint and the production callers that record that stage. |
| Q09 | Which CI job creates the nextest archive and which job consumes it? Cite the producer and invocations that consume the archive. |
| Q10 | Locate the disk-hygiene idle checks for the main target and other targets. Explain what idle periods they apply and where the checks run. |
