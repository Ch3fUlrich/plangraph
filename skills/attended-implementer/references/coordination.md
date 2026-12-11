# Coordinators and messages

Read when you start or replace a coordinator, or exchange messages with one.

## Contents

- Starting and replacing a coordinator
- The two inboxes
- Delivery
- Waiting

## Starting and replacing a coordinator

1. Start only what the owner allowed. Launch through the spawner (`plangraph_session_launch`,
   `plangraph_session_relaunch`); no hand-rolled launcher.
2. Read the original's launch spec first and copy its model, effort, host and options exactly.
   Check the new session's reported settings against it before you mark it ready
   (`plangraph_session_mark_ready`); a mismatch is stopped and relaunched, not accepted.
3. Give it a brief: goal, batch and item keys, write set, done check, the standing rules of
   `SKILL.md`, and an output format of at most 10 lines.
4. Stop a coordinator that is done or idle with no pending work; a stopped session holds no
   claims (release them first). Replace one that is down per the liveness script, not on a guess.

## The two inboxes

- One directory per direction, paths in the site file: yours (the peer writes, you read) and the
  peer's (you write, it reads). One file per message, named by time and sender.
- Fixed 30-minute passes. At a pass: read every file in your inbox at once, mark each read, act,
  and write one answer of at most 40 lines to the peer's inbox. Between passes read nothing
  and send nothing.
- Immediate messages (direct send, bypassing the pass) only when production is breaking or work
  is being destroyed; the message says which in its first line.

## Delivery

- A message is delivered when the peer's reply or read mark exists. A direct message queued
  behind a running turn is not delivered; do not count it. After one pass without a mark, resend
  the same content once and look at the peer's liveness stamp.
- Resolve the peer's live session name right before every direct send; sessions hand off and an
  old counter name fails.
- A coordinator of another vendor's agent reads queued messages only after its turn ends; send
  through its steer channel so a running turn takes the message.

## Waiting

Wait with one background command that exits or a task notification; never poll or sleep.
