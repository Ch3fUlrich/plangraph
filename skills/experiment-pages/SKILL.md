---
name: experiment-pages
description: Publish an experiment, decision test or model study as one web page in its own question folder, and keep the generated overview of all experiments current. Use when a result must be shown to the person who decides, when a script or figure justifies a decision, when a new question folder is added, or when the overview of experiments is stale or missing a folder.
---

You write up one experiment so that the person who decides can see the evidence, and a
later reader can find it, run it again and see where it stops. You add no analysis here:
the numbers come from `skills/evidence-acquisition/SKILL.md` or, for a model, from
`skills/scientific-model-building/SKILL.md`.

`skills/evidence-article/SKILL.md` owns the writing rules, the claim file and the rule
that an accepted result is replaced, never edited. This skill adds the web page and the
overview. A measured change to the system is an evidence article; a question about data,
a method or a model is an experiment page. A study that is both keeps each number in one
place: the article records the measured effect and links to the page.

## The question folder

One folder per question, in the tracked folder the repository names for this. Name it for
the question it settles (`do-both-clocks-start-together`), never for the method
(`cross-correlation`): the listing should read as the questions that were settled.

```
<question>/
  README.md      the argument (five parts, below)
  run.*          the driver: calls library code, holds no copy of it
  data/          the compact table behind every figure and number
  numbers.json   every number the text quotes (id, value, unit, data file), written by
                 the driver; a `claims.jsonl` handed over with the evidence replaces it
  report.html    the page, built by the repository's own generator
```

The README answers, in this order: **the question**; **why it was asked** (what could
not go on without an answer); **what was done** (the method and the command that runs it
again); **how it was checked** (the controls, and what would have shown the answer to be
wrong); **the answer**, with its numbers and with what it does **not** establish.

Evidence lives beside its driver, in version control. A figure that exists only in an
ignored output folder is lost at the next clean checkout, and its claim stays behind
without it. Anything that changes state (a migration, a backfill) is not an experiment
and does not belong here.

## The page

1. **Open with the decision.** Per question one recommended value or action, then the
   evidence. The reader decides from the page, so a table of recommended numbers without
   the figures behind it is not enough.
2. **Show what changes under each choice.** One figure per question, the choices side by
   side on the same data. Mark what is measured, what is an individual point and what is
   a range over trials. Name the tested condition in a visible label or legend; a hover
   may add detail. A sketch made for planning is labelled as a sketch.
3. **Give every figure its three lines**: the question it answers, the definition of
   what is plotted, and how to read it. Define each term at first use.
4. **Say what it means**: why the recommendation follows, what each alternative costs,
   and where the evidence stops. Put a limit on the figure it limits, not in a footnote.
5. **Keep what failed.** Dropped trials, a control that was contaminated and a result
   nobody hoped for are shown with the same care.
6. **For a model study** show the registered plan, the baselines, every trial with its
   decision, the headline with its interval and unit count, and the per-unit results.
7. **No number by hand.** The text takes each number from `numbers.json` or the handed-over
   `claims.jsonl`; a check compares the two and fails on a number that is not registered.
8. **Self-contained.** The page loads no script, font or style from another host, so it
   opens offline and in ten years. No identifier of a subject, host name, private path or
   secret is in the page or its data.

Use the repository's own page generator and its checks. If it has none, write a plain
HTML page by the rules above and say so in the report; do not add a second generator
beside an existing one.

## The overview

- **One hand-written file** feeds the overview: the topic file. It assigns every question
  folder to exactly one topic. Everything else on the overview is derived from the
  folders: title, question and answer from the README, the date from the last commit (a
  file time changes on copy), the count of figures.
- **The index is generated**, never edited by hand, and holds no build time, so two builds
  of the same tree are equal.
- **Four guards**, each with a test that passes and a test that fires: every folder is
  in the topic file exactly once and no name is there without a folder; a stored index
  equals a fresh build; every folder has its README parts and its page; a page equals a
  fresh build from its stored data and numbers (where the data cannot be stored, the page
  names the digests it was built from).
- **A new folder is not done** until it is in the topic file, the index is rebuilt and
  the guards pass.
- Folders older than the page rule are exempt from the page guard only, by a list that
  was recorded once. A test fails when the list gains a name or still holds a folder that
  has its page.

## Before you report

- The driver ran from a clean checkout and wrote the data, the numbers and the page.
- The number check and the offline check passed; quote their summary lines.
- The page was read once at phone width, in the light and the dark theme, and its marks
  can be told apart without colour.
- The reader test of the evidence-article skill: a reader of another model family who
  sees only the folder can say what was decided, by how much, and how sure.
- The overview was rebuilt and shows the folder under its topic.

## Report

Max 10 lines: the folder, the question and the answer in one sentence each, the checks
with their verbatim summary lines, the topic it is listed under, and what is not done.
