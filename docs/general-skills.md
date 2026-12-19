# General skills and project fits

Plangraph publishes six reusable skills under `skills/`: coding practices
(`coding-principles`), planning (`plangraph-planning`), testing and CI
(`test-coverage`), review (`review`), parallel work (`parallel-work`), and research
(`research`). Each skill's `Project fit` heading lists the choices a project makes.
The `<!-- end general skill -->` line ends the general text. Plangraph's own guidance
below that line applies when working in this repository.

## Apply and check a project fit

A project fit links to a reusable skill and records the version it was written
against. The source checkout provides `skills/NAME/SKILL.md` with front matter
that names and describes the skill.

```sh
plangraph skill fit "$source" "$project" coding-principles
plangraph skill check "$source" "$project" coding-principles
```

`fit` creates `.claude/skills/coding-principles/SKILL.md` in the existing project
directory. It records the SHA-256 of the general text and preserves any existing
project skill. Fill in the project fit with the relevant commands and scope.

`check` reads both files and exits 0 for `CURRENT`, 1 for `DRIFT`, or 2 for an
invalid or unreadable file. When the general text changes, review it, update
the project guidance where needed, and record the version printed as `current`.
