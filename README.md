# plangraph

A plan-graph for agent-driven work: items with owner, estimate, dependencies and evidence;
computed **ready / blocked / critical path**; "done" items are locked; and one self-contained
HTML page that shows the plan to a human.

![plangraph page: Projects tree in the sidebar, project/phase graph on the right](docs/screenshot-plan-graph.png)

*The current synthetic demo snapshot has 2 projects, lighthouse and orchard, and 8 items. The
sidebar in the screenshot is a filter: a project > phase > task tree in project colours (planning, implementation
and review have different symbols; a switch on each project/phase filters every page). The sidebar
edge can be dragged to resize it. Pages sit in the header: Graph, Table, Decisions & Q&A, Needs You, Settings.*

![plangraph table page: tasks grouped by state, each group with its own progress bar](docs/screenshot-table.png)

*Table page: dense tables grouped by any column (project, phase, task type, state, agent, dates, links),
one table and one progress bar per group; hover a decision/question chip for a preview. The Decisions &
Q&A page connects each decision/question to task, phase and project and lets you answer in the page
(answers are kept locally and exported as JSON for the keeper).*

## What is in the repo

| path | what |
|---|---|
| `src/plangraph/render.py` | snapshot JSON → one self-contained HTML page (`python -m plangraph.render`) |
| `src/plangraph/web/` | the page's own CSS/JS (graph, table, sidebar, filters) |
| `src/plangraph/views*.py` | pure views over a snapshot: ready, blocked, critical path, slack, brief |
| `src/plangraph/keeper/` | the plan-keeper service (PostgreSQL, auth, evidence verifiers) |
| `src/plangraph/spawner/` | agent spawner & model routing catalog (SQLite WAL, OmniRoute ACP-first, cross-family review, MCP server) |
| `tools/` | batch apply, markdown sync, plan check, importer |
| `examples/` | fictional plans, a batch, `snapshot.json` |
| `docs/` | proposal, spec, runbook, UI/UX reviews |

## Setup (15-minute local quickstart)

Requirements: Python 3.11+ (`pyyaml`, `cryptography`, and `jsonschema` are installed via `pyproject.toml`), `git`, and optionally `pytest` for the tests. The rendered page needs no build step (`--cdn` loads Cytoscape/dagre/elkjs from CDN; vendored Cytoscape/dagre live in `vendor/`).

```bash
git clone https://github.com/<owner>/plangraph.git
cd plangraph
pip install -e '.[postgres]'
PYTHONPATH=src python -m plangraph.render --snapshot examples/snapshot.json --out plan.html --cdn
```

Open `plan.html` in a browser (or serve it: `python -m http.server --directory .`).

The keeper walkthrough needs Docker. It starts a disposable PostgreSQL 16 database on
a dynamically allocated loopback port and passes `PG_DSN` to the keeper. The clean-container
CI job runs the render and keeper commands in Python 3.12 with the pinned dependencies from
`requirements-ci.txt`. The Python container shares the PostgreSQL service's network and
connects to `127.0.0.1:5432/keeper`. The job verifies that the rendered page is nonempty and
that `demo:LOCAL-1` reaches `done`.

```bash
(
set -euo pipefail
POSTGRES_ID=$(docker run --rm -d -p 127.0.0.1:0:5432 \
  -e POSTGRES_HOST_AUTH_METHOD=trust -e POSTGRES_DB=keeper postgres:16)
trap 'docker stop "$POSTGRES_ID" >/dev/null' EXIT
for _ in $(seq 1 30); do
  docker exec "$POSTGRES_ID" pg_isready -h 127.0.0.1 -U postgres -d keeper && break
  sleep 2
done
docker exec "$POSTGRES_ID" pg_isready -h 127.0.0.1 -U postgres -d keeper
POSTGRES_ADDRESS=$(docker port "$POSTGRES_ID" 5432/tcp)
export PG_DSN="postgresql://postgres@$POSTGRES_ADDRESS/keeper"

mkdir -p .keeper-demo && chmod 700 .keeper-demo
git init --quiet .keeper-demo/repo
ROOT=$(git rev-parse --show-toplevel)
python -c 'import json, os; print(json.dumps({"db": "keeper.db", "snapshot": "plan.snapshot.json", "repos": {"demo": {"path": os.path.abspath(".keeper-demo/repo"), "ref": "HEAD"}}}))' > .keeper-demo/config.json
chmod 600 .keeper-demo/config.json
export PG_CONFIG="$ROOT/.keeper-demo/config.json"

python -m plangraph.keeper.cli admin init --router router | awk -F': ' '/token/{print $NF}' > .keeper-demo/router.token
chmod 600 .keeper-demo/router.token
python -m plangraph.keeper.cli admin import examples/plans --as router
python -m plangraph.keeper.cli admin add-principal worker --role worker --projects orchard,lighthouse,demo --family codex | awk -F': ' '/token/{print $NF}' > .keeper-demo/worker.token
python -m plangraph.keeper.cli admin add-principal reviewer --role reviewer --projects orchard,lighthouse,demo --family gemini | awk -F': ' '/token/{print $NF}' > .keeper-demo/reviewer.token
chmod 600 .keeper-demo/worker.token .keeper-demo/reviewer.token

python -m plangraph.keeper.daemon --config "$PG_CONFIG" --host 127.0.0.1 --port 8765 --ready-file .keeper-demo/ready.json &
DAEMON_PID=$!
trap 'kill "$DAEMON_PID" 2>/dev/null || true; docker stop "$POSTGRES_ID" >/dev/null' EXIT
for _ in $(seq 1 50); do [ -f .keeper-demo/ready.json ] && break; sleep 0.2; done
test -f .keeper-demo/ready.json
export PG_URL=http://127.0.0.1:8765

cat > .keeper-demo/item.json <<'EOF'
{"items":[{"project":"demo","id":"LOCAL-1","title":"Verify local check","description":"Why: exercise local keeper.\nHow: run a check and commit.","done_criteria":"Local check exits 0 on commit.","evidence_kinds":["local"],"note":"no deploy needed: local quickstart","review_tier":"standard"},{"project":"demo","id":"GOAL","kind":"goal","title":"Demo goal","description":"Why: reach a goal in local demo.\nHow: depend on LOCAL-1.","done_criteria":"Demo item complete.","depends_on":["demo:LOCAL-1"],"evidence_kinds":["local"],"note":"no deploy needed: local quickstart","review_tier":"standard"}]}
EOF
PG_TOKEN_FILE=.keeper-demo/router.token python -m plangraph.keeper.cli define --file .keeper-demo/item.json
PG_TOKEN_FILE=.keeper-demo/worker.token python -m plangraph.keeper.cli claim demo:LOCAL-1

# Make a local commit and record the check's exit code:
git -C .keeper-demo/repo -c user.name=readme-demo -c user.email=demo@example.invalid commit --allow-empty -m "demo: local check"
CHECK_COMMAND='python3 -c "print(1)"'
CHECK_EXIT=0
bash -c "$CHECK_COMMAND" || CHECK_EXIT=$?
PG_TOKEN_FILE=.keeper-demo/worker.token python -m plangraph.keeper.cli evidence demo:LOCAL-1 \
  --kind local --commit "$(git -C .keeper-demo/repo rev-parse HEAD)" --command "$CHECK_COMMAND" --exit-code "$CHECK_EXIT"
PG_TOKEN_FILE=.keeper-demo/worker.token python -m plangraph.keeper.cli submit demo:LOCAL-1
PG_TOKEN_FILE=.keeper-demo/reviewer.token python -m plangraph.keeper.cli verdict demo:LOCAL-1 --pass
PG_TOKEN_FILE=.keeper-demo/worker.token python -m plangraph.keeper.cli show demo:LOCAL-1
)
```

Run the tests (the keeper tests need Linux/macOS or WSL):

```bash
PYTHONPATH=src python -m pytest tests -q
# UI/render only, works on Windows too:
PYTHONPATH=src python -m pytest tests/test_ui*.py tests/test_render*.py tests/test_views.py -q
```

Keeper, batches, agent spawner and the public/private repo split are described in `docs/KEEPER.md`,
`docs/SPAWNER.md`, `deploy/README.md`, `docs/BATCH.md` and `docs/PUBLIC.md`.

## Why our own app instead of an existing tracker

We looked at Beads (and a keeper in front of it), YAML-in-git, graph databases with policy, Gas
Town, project tools (Vikunja, Plane, OpenProject, Jira, OneDev, Forgejo), workflow engines and small
agent-task tools; the comparison is in `docs/PROPOSAL.md`. For now we build our own, for two reasons:

1. **Development speed.** A small PostgreSQL-backed keeper plus a static page is something we can change in
   an afternoon. The plan model (ready/blocked, locked done items, evidence, per-field ownership)
   is the product; we do not want to wait on, or fork, someone else's schema to change it.
2. **Churn in the alternatives' APIs and MCP surfaces.** The agent-task tools we evaluated change
   their commands, tool names and storage often (several are alpha). An agent workflow that
   depends on a moving MCP/API breaks silently; ours is a small, pinned, tested surface.

None of the existing tools had all of: network view, computed ready/blocked, locked done items
and an agent API. We reuse the parts that are stable (Cytoscape.js, dagre, Python `graphlib`) and
borrow ideas from Beads (ready/blocked, claims, critical path). Revisit this when an alternative's
interface stops moving.

## Status

Work in progress. Plans, batches, status and handoffs live in a separate private data repository (SPLIT-DATA-REPO).
## OpenCode lane wake runner

The local lane runner supports `once` or `loop --interval 30 --idle-min 5`.
Pass `--port PORT --password-file FILE --state STATE --inbox INBOX --cursor CURSOR --log LOG`;
use `--session-id ID` instead of `--state` for an explicit session.
The password file must be mode 0600. Inbox lines are tasks; `STOP` terminates
the runner. Keep one cursor per inbox, and retain it across restarts.
Delivery is at-most-once: a locked, atomic, fsynced cursor reservation precedes
POST, so crashes or ambiguous failures can lose a task but never replay it
automatically. A persisted message snapshot prevents repeat wakes during the
same observed idle period. Logs contain metadata only; exit codes are 0 success,
2 usage/configuration/HTTP errors, and 3 server unavailable.
Run the tool with Python:

```sh
python tools/oc_lane_wake.py --help
```

## Lab profile

Enable `[lab]` in the [site config](docs/site-config.md#lab-profile) to use
non-training routes for private repositories and refuse listed data paths during
prompt assembly. Lab writers use the worker's Landlock jail and an independent
held-out gate. After review and checks pass, the supervisor publishes a lane
branch as a draft pull request for a human to review and merge.
