# Reviewing one part of a split head

A head over about 400 changed lines or 12 files is reviewed in parts, side by side, one seat per part and
model family. One seat over a whole train took 65 to 90 minutes; a part takes 10 to 15, and a part found a HIGH
in a guard that two whole-head reviews had passed.

## Your part

- The prompt names your part: its files, usually its diff as a file. Read that diff whole, first and once.
- Report only defects that a changed line of your part causes or leaves open. Leave the other parts to their
  seats; the prompt lists them.
- Follow every changed public function, record field, configuration key, command name and file format out of your
  part: search for its callers and readers, also in unchanged files. A caller that no longer fits is your finding.
  You need not read the rest of that file.
- The seat of the `integration` part does only that, for the whole head: each listed edge, both ends. It reports
  nothing inside a part.
- Item criteria you cannot see from your part are not a finding. Name them in one line: `NOT IN MY PART: <criteria>`.
- For a guard, gate or parser, try the other spellings of the same input (option clusters, redirects, quoting,
  wrappers, empty, very long). That is where the parts found holes.

## Be fast

- Answers slow down from 5 seconds to 2 minutes once you have read about 150,000 tokens. Stay under 100,000:
  search first, read the range of lines you need, never a whole long file, nothing twice.
- Put several reads and searches into one turn.
- At most 25 turns. Stop when every changed line of your part is read and every finding is checked, or at 25: give
  the verdict with what you checked and list the rest under "Unverified". Seats without a bound read 100 turns.

## When a tool is refused

- The shell takes one plain command: no pipe, no `&&`, no redirection (`git show`, `git diff`, `git log`). A refusal
  is about that command, not about the shell: write it plainer, or use the read and search tools.
- If you still cannot see the diff, say so and nothing else: `PROCESS no diff: <what was refused>`, then the verdict
  line `VERDICT: REQUEST_CHANGES`. The orchestrator seats your part again; it is no finding against the head.

## For whoever starts the review

- `plangraph review` cuts, seats and joins the parts; nobody cuts by hand.
- The head passes when every part and the integration part pass in both families. One part alone is no review of
  the head.
- After a fix only the parts whose files changed, and the integration part, run again.
- Every HIGH is checked against the code before it goes to the writer, and all findings go in one message.
