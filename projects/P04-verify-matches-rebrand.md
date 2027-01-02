# [x] Project P04: Make `press verify` and `press rebrand` agree (v7.1.0)

**References**

- **Trunk:** [PROJECTS.md](../PROJECTS.md)
- **Prior art:** [Audit of `press verify`](../docs/research/0001-press-verify-audit.md)

**Goal/Requirement**: If `press verify` passes, `press rebrand` works. `press rebrand` never reports success while
old names remain, and never refuses a correct project after it has written files.

**Out of Scope**

- Audit findings F6 to F11
- Removing `press` from new projects (P03)

### Tests & Tasks

- [x] [P04-TS01] Old names in other spellings, binary files, and built-in excluded folders stop the receipt
- [x] [P04-TS02] A project whose names are all one word can be pressed, and then passes `press verify`
- [x] [P04-T01] Search the pressed project for the old names with the strict search (F1)
- [x] [P04-T02] Accept longer names that a rewrite already covers (F4, part 1)
- [x] [P04-T03] Say that files changed when the last check fails (F4, part 2)
- [x] [P04-T09] Accept unused `[[verify.ignore]]` entries in a pressed project
- [x] [P04-TS03] `press verify` refuses each rule mistake that `press rebrand` refuses
- [x] [P04-T04] Run the same rule checks in both commands (F2)
- [x] [P04-T05] Name everything that was skipped, in text and JSON (F3, F5)
- [x] [P04-TS04] A name combination that cannot work is refused before the first write
- [x] [P04-T06] Check the real answers in a private copy before writing (F4)
- [x] [P04-T07] Try several shapes of made-up names in `press verify` (F4, part 3)
- [x] [P04-T08] Press copies of the three public templates in CI, and update their pins

### Automated Verification

- `just check` passes
- `press verify` still passes on the four launch blueprints
- `cargo semver-checks` finds no breaking change since v7.0.1

### Manual Verification

- Press each launch blueprint with same-shape, one-word, and unrelated names
