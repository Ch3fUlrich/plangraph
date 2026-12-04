# Navigation benchmark

The original comparison plan was frozen on 2026-12-03 UTC. This protocol
uses the `pg-ctx` navigation index available on the candidate base. The unit
is one task in one tool arm. Measure correct, complete answers before
comparing calls, input tokens, output tokens, and end-to-end seconds. Report
false relationships and tool startup costs as guardrails. The historical
pilot is retrospective. The run below is prospective and has no independently
scored rows yet.

## Run on a coordinator-authorized build host

1. Freeze one candidate commit and record `git rev-parse HEAD` and
   `git rev-parse 'HEAD^{tree}'`. Build the CLI with
   `timeout 540 cargo build --locked --manifest-path rust/Cargo.toml -p pg-ctx --bin pg-ctx`.
   Record binary path, tool versions, hardware class, and the start and end
   of each arm's UTC window. Use the same checkout for every arm. Time
   `pg-ctx nav-build` separately and confirm its `index_commit` is the frozen
   commit before any measured lookup.
2. Give each solver only its assigned [task](tasks.md) and tool arm. Use
   fresh sessions with the same model, reasoning effort, time budget, and
   output allowance. Randomize the order of the arms across tasks. Keep the
   scorer's [reference rubric](references.md), previous answers, and all
   pilot measurements outside the solver's tool view. Exclude
   `docs/evidence/navigation/**` from file and text searches in every arm and
   withhold `pg-ctx` output that points into that directory.
3. A uses text search and targeted reads. B starts with `pg-ctx nav` for
   symbols or paths and can use A's tools. C starts with Serena and can
   use B's tools. D starts with Graphify and can use B's tools. For questions
   about string dispatch or YAML, every arm can verify the text directly.
   Run all ten tasks in each arm. Q01, Q02, Q03, Q04, and Q10 form the
   prespecified language-server comparison subset.
4. On the approved host, run Serena against the absolute candidate
   worktree path. With the provisioned Serena 1.7.0 use
   `timeout 540 serena project health-check .` from the worktree after
   confirming the pinned Rust toolchain has `rust-analyzer`. Verify
   `find_symbol` and `find_referencing_symbols` on a real Rust function and
   a real Python function before beginning the measured arm. Keep health
   output, language-server versions, time to usable references, peak RAM,
   disk growth, and Rust workspace coverage. Verify the nested
   `rust/Cargo.toml` workspace loaded. Serena's `python` key selects Pyright.
   [Serena 1.7.0 project configuration](https://github.com/oraios/serena/blob/v1.7.0/src/serena/resources/project.template.yml)
5. The planned `Navigation artifacts` workflow would generate the Graphify
   index from a clean checkout. CI wiring requires a `Gate-Edit` decision.
   Mark arm D unavailable until Graphify and the workflow are provisioned on
   the coordinator-authorized Linux runner. The experiment
   builds the committed source archive with the benchmark directory
   excluded and records its version, tree, wall time, and peak RAM. Confirm
   the artifact's tree matches the candidate. Query the graph from the
   candidate's session with `graphify query 'QUESTION' --graph GRAPH.json`,
   or use `graphify path` and `graphify explain`. Verify graph edges against
   source. [Graphify command reference](https://github.com/Graphify-Labs/graphify)

## Sealed-head definition probes

The [definition probes](definition-probes.tsv) exercise one prerequisite for
the five language-server tasks. Use one lookup per distinct task, name, and
search path. A `.` search path means the repository. Two rows for the same
lookup require both citations. Use the declared name exactly and retain only
public production Rust and Python definitions. Record all returned candidates
so the scorer can distinguish scope misses from missing citations.

For the candidate, use `pg-ctx nav NAME` for a repository-wide lookup and
`pg-ctx nav PATH` for the single-file lookup. Read the `symbols` array and
apply the exact name and public production filters to those rows. The
`location.start_line` field is already one-based. Use the same name and path
constraint with Serena's `find_symbol`. Normalize any zero-based offsets
before checking both the path and the declaration line. Run the same lookups
with anchored declaration text search for the baseline. Record the candidate
binary hash, source tree, whether the index was built or reused, and each
arm's startup and lookup times. Keep Serena activation time separate from its
lookups. The TSV records declaration locations on the re-anchor base. If the
benchmark uses a later commit, resolve any moved declarations before scoring.

These probes are unblinded and score definition citations only. Use the ten
original tasks for claims about caller coverage, tool adoption, or complete
navigation answers. Mark arms that could not run as unavailable.

## Record and decide

Keep raw tool transcripts, answers, scoring, and resource logs for every arm.
The per-task row schema is
`head,tree,task,arm,start_utc,end_utc,tool_calls,input_tokens,output_tokens,seconds,complete,false_links,outcome,transcript_sha256`.
Count every tool request. Take token counts from the harness and leave missing
counts blank. Use `timeout`, `failed`, and `contaminated` outcome labels in
addition to `finished`. Keep those rows visible. Only blind, valid rows can
support a paired comparison. The scorer checks cited call sites before
seeing the arm label. Preserve the exact commands or MCP requests, result
hashes, and scored answers in the build-host evidence bundle.

Retain the definition index if B answers at least as many tasks correctly
as A and improves calls, tokens, or seconds without raising false links.
Keep Serena if C is complete on at least four of the five semantic tasks,
uses less than half of A's input tokens on those tasks, and fits the host's
admitted startup and memory budget. Keep Graphify only if D completes more
of the same ten tasks correctly than C, or ties on correctness and reduces
median end-to-end seconds, with no increase in false relationships and
with its build cost within the admitted budget. A missing or contaminated
comparison leaves the Graphify artifact experimental.
