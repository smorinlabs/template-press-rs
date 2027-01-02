# [~] Project P06: Close the last cases where `press verify` and `press rebrand` disagree (v8.0.0)

**References**

- **Trunk:** [PROJECTS.md](../PROJECTS.md)
- **Successor of:** [P05](P05-verify-followups.md)
- **Related:** [P03](P03-self-removal.md), which removes `press` from new projects

**Goal/Requirement**: If `press verify` passes, `press rebrand` does not fail because of the template.
Both commands give the same answer with and without `--keep-press`.

**Out of Scope**

- Running the commands of a template in `press verify`
- These limits, which the rules reference describes:
  - `press verify` cannot know whether a command removes the entry of a deleted crate from `Cargo.toml`, so it only
    warns (case 3).
  - `press verify` only warns if a command may need a deleted file, for example with `||` or `docs/*.md` (case 5).
    It does not find a path that is joined to a short option, such as `-fnotes.txt`.
  - `press verify` cannot see the output of a command, so an old name in it fails only in `press rebrand` (case 6).
  - `press verify` cannot know whether a command writes a new name, so it only warns (case 7).
  - `press verify` cannot know the new names, so only `press rebrand` can refuse a listed path that contains one
    (case 8).
  - `press verify` passes if Git tracks a file that an ignore rule matches and that the press renames, but
    `press rebrand` does not see the renamed file and fails.
  - `press verify` says nothing about these cases, by decision, because it allows uncommitted changes and does not know
    the options of the next `press rebrand`. `press rebrand` refuses them before it writes:
    - a file in `files` or `blocks` that Git does not track, or that has uncommitted changes
    - a rules file or stub with uncommitted changes, with `--allow-dirty`
    - a call to `press` in a template with `enabled = false`, with `--remove-press`

### Tests & Tasks

- [x] [P06-TS01] A program that only `.git/info/exclude` ignores, also in a linked worktree
- [x] [P06-T01] Use the repository's `info/exclude` in the private copies
- [x] [P06-TS02] A program that links to a file of `[[remove]]`
- [x] [P06-T02] Refuse that program before writing
- [x] [P06-TS03] A removed crate that `members` matches or names, and what else refers to it
- [x] [P06-T03] Follow Cargo for crates that `[[remove]]` or `[self_remove]` deletes
- [x] [P06-TS04] A `stub_file` in a folder that the press renames
- [x] [P06-T04] Accept `{package_name}` in `stub_file`, and refuse a fixed old name
- [x] [P06-TS05] A command that reaches a file of `[[remove]]` inside an argument or through a link
- [x] [P06-T05] Check `[[remove]]` like `[self_remove] files`, and accept `cd folder && sh file` for another file
- [x] [P06-TS06] Generated UTF-16 text with and without an old name
- [x] [P06-T06] Search generated UTF-16 files
- [x] [P06-TS07] A name that the new project has only if a command writes it
- [x] [P06-T07] Warn about such a name, also in the JSON output
- [x] [P06-TS08] A listed path that contains the new package name in a generated folder
- [x] [P06-T08] Say in the message of `press rebrand` what to change, and describe the limit

### Automated Verification

- `just check` passes

### Manual Verification

- Run `press verify` and `press rebrand --keep-press` on each launch blueprint
