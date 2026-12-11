# Item standard: what a keeper item holds before a writer gets it

A writer works from the item alone. Anything it must look up is a defect of the item: every run pays
for it again. Whoever creates the item fills it in while the facts are in front of them.

## Before you create one

Search the whole keeper (open, done, cancelled) for the failure, not only for its words.

- Open match: add the evidence to it. Done match: its fix did not hold, so reopen it and say why its gate
  missed this. Create nothing in either case.
- One cause is one item, however many tests, runs or hosts show it. A red test of an open pull request
  belongs to that pull request.
- No match: create it, and name the two nearest items and why they are something else.

## What it holds

`Why:` and `How:` are the keeper's own labels; the other fields are labelled lines under `How:`.

| Field | Content |
|---|---|
| Why | what happens, measured: date, run or file, number, whom it stops |
| Outcome | one sentence: what is true afterwards |
| Where | every file to change and its entry points as `path::Symbol`, checked with `pg-ctx nav` |
| Callers and tests | who calls those symbols, which test files name them (by machine: index and `git grep -w`) |
| Reuse | the existing function, table or command to extend; what not to build |
| Decisions | each choice the writer would otherwise make; what is out of scope |
| Interface | signatures, command lines, configuration keys, exit codes, refusal texts |
| Tests | file, name, input, expected result; they fail today |
| Check | one command, exit 0 means done |
| Live | one readback command, the host's role, the expected output; or `none` |
| Relations | `depends_on`, `supersedes`, files shared with running items |
| Size | token estimate and risk tags |

"Properly", "as needed" and "etc." are missing decisions. A path and a symbol, never pasted code.

An old item that falls short gets its missing fields before it joins a batch, once, from whoever forms
the batch. One that cannot be filled in is not ready; one that nobody can explain is cancelled.
