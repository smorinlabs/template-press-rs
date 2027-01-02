# Self-removal: `press rebrand` removes `press` from the new project

Status: approved by the owner on 2027-01-01 after two adversarial reviews. Changed the same day after three reviews of
the plan; see [Changes after approval](#changes-after-approval), which the owner also approved. Based on `press` 7.0.0 (`8dc2dfb`).

## Intent

A project made from a template is not a template, so it does not need `press verify`. Today each new
project keeps the workflow, hook, recipe, dependency, rules, and stubs until someone deletes them by
hand. Four projects needed that cleanup. Most templates do not produce templates, so `press` should leave by
default. A template whose output is itself a template turns this off.

## Goals

- Self-removal is on by default. A template turns it off in `press/press-rules.toml`. The person running
  `press` can override either choice for one run.
- `press` never reports success while the new project still calls a `press` that was removed.
- Everything the template lists or marks is gone from the new project: workflow, hook, recipe, dependency,
  tests. Lockfiles that the template rebuilds lose the dependency too.
- A run that fails before the new project is verified leaves no receipt, as today.

## Non-goals

- Cleaning projects that were already pressed.
- Changing the blueprints. Each adopts the setting in its own pull request after the release.
- Removing text from files without comments, such as JSON. Reword the text so that it fits both outcomes. An
  `[[edit]]` rule can strip it, but that rule also runs with `--keep-press`. The reference must say so.
- Rewording text. Markers only cut whole lines. See "Checked against real removals".
- Fixing formatting. Template authors place markers so that the remaining text is well formatted.

Apart from its own rules file and stubs, it must never delete something the template did not list or mark.

## Approaches

| Approach | Trade-off |
| --- | --- |
| **A. Template setting plus per-run override (chosen by the owner)** | Needs a release and markers in each template. Nothing to remember per run. |
| B. Command-line flag only | Smaller, but forgetting the flag leaves `press verify` in the project. |
| C. Cleanup scripts in each blueprint | No release, but `press` refuses to delete its own rules file, and each script is maintained separately. |

## The setting

```toml
[self_remove]
files = [".github/workflows/press-verify.yml"]
blocks = ["lefthook.yml", "Justfile", "pyproject.toml", "AGENTS.md"]
```

A template whose output is itself a template opts out:

```toml
[self_remove]
enabled = false
```

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | `true` | Whether `press rebrand` removes `press` when no flag is given. |
| `files` | none | Whole files to delete. |
| `blocks` | none | Files that contain marked sections to cut. |

A missing table, or a missing rules file, means the defaults: removal is on and nothing is listed. `files` is
separate from `[[remove]]` because `[[remove]]` always deletes, so `--keep-press` could not keep those files.
Paths use the template's current names, have no patterns, and are translated after a rename, as in the other
rules.

`press` also deletes `press/press-rules.toml` and every `stub_file` under `press/stubs/` that a `[[reset]]` rule
names, for all platforms. These need no listing. A stub stored anywhere else may be shared with the project, so
it is deleted only if listed. Other files under `press/`, such as a pinned requirements file, must be listed.
`press` keeps `press/press-source.toml` and `press/press-receipt.toml`, which record where the project came from.

### Leftover calls

Before any write, `press` searches the planned result for calls to what it is about to remove: `press verify`,
`press clean`, `press check-tools`, `press-verify`, `press-rules.toml`, `press/stubs`, each deleted path, and a
`template-press` dependency. `press` must be a whole word, so `compress verify` does not match. The result includes
text that `[[reset]]` rules will write. The source config and receipt are not searched.

| Where the match is | Effect |
| --- | --- |
| Any file except Markdown | Refuse, and list every file and line. |
| Markdown | Warn, with a count for each file. An outdated sentence does not break a project. |
| `press rebrand`, in any file | Warn. It is a setup instruction, not something a finished project runs. |

After removing itself, `press` warns against making `press-verify` a required check if a remaining Markdown file
mentions it. GitHub would wait forever for a check that no longer exists.

This is the rule for a missing table and for an incomplete list. The author completes the list or sets
`enabled = false`. The person running `press` can use `--keep-press`.

The final text of `[[edit]]` and `[[regenerate]]` targets does not exist yet, so they are searched after those steps.
A match there fails the run without a receipt. Matches already present in an `[[edit]]` target are also listed
before the run as possible leftovers. The search finds text, not behavior: a comment can
cause a refusal, and a call built from variables is missed.

### Markers

```yaml
pre-push:
  commands:
    # press:template-only start
    press-verify:
      run: just press-verify
    # press:template-only end
    test:
      run: just test
```

- A marker is alone on its line, in a `#`, `//`, or `<!-- -->` comment. Other text is never a marker.
- `press` deletes both marker lines and everything between them.
- Nested, unclosed, or unopened markers are errors. So is a file in `blocks` without any marker, unless a
  valid receipt says `self_removed = true`.
- A template whose names would rewrite the marker text, such as an `app_name` of `press`, cannot use `blocks`.
  `press` refuses before any write.
- `.gitignore`, `.gitattributes`, `.gitmodules`, and `[[reset]]` targets cannot be in `blocks`.

### Flags

| Flag on `press rebrand` | Effect |
| --- | --- |
| `--keep-press` | Skip self-removal. Markers stay in the files. `[[remove]]` and `[[edit]]` rules still run. |
| `--remove-press` | Remove, even with `enabled = false`. The search for leftover calls still applies. |

The flags cannot be combined. `--dry-run` lists every file and block to be removed, and every leftover call.

## Order of work

1. **Before any write:** validate the table, files, and markers, and search for leftover calls. Every file to be
   deleted or cut, including the rules file and stubs, must be tracked by Git with no uncommitted changes, even
   with `--allow-dirty`. No listed path may also be a `[[remove]]`, `[[reset]]`, or `[[regenerate]]` target. A
   `blocks` file may be an `[[edit]]` target. Control files are refused.
2. Rewrite, reset, and rename, as today.
3. **Delete `files` and cut `blocks`** in the existing removal step. This comes before `[[edit]]` and
   `[[regenerate]]`, so lockfiles are rebuilt without `press`. Turn `files` into ordinary removal rules before the
   existing checks run: those checks read the rules, not the removal plan.
4. Run edits, regenerations, the search for leftover names, and the final `press verify` in a private copy.
   That check needs the rules and stubs, so they still exist here. Then confirm that the deleted files are
   still gone and search the edited and regenerated files for leftover calls.
5. Write `press-source.toml`, then the receipt. **Then delete the rules file and the stubs.**

The receipt comes before the last deletions because the project is already verified at that point. If a deletion
fails, `press` exits with `1`, says that the rebrand is complete, and lists what is left to delete. It does not print
the instructions for restoring files from Git, which would discard a good result. An interruption leaves either the
rules file or a receipt that records the removal, so the next run never proceeds without the template's rules.

## After self-removal

The receipt lists the deleted files, stubs, and cut blocks. It gains `self_removed = true` only if there was a rules
file to delete. When it says so and the rules file is missing:

- `press rebrand` refuses, even with `--force`. Running without the template's rules could rewrite protected
  names. The message recommends a fresh copy of the template. It also says how to find the commit that still has the
  rules file and stubs, because restoring them lifts the refusal.
- `press verify` exits with `2` and says that `press` removed itself. A leftover call in CI then fails
  visibly instead of passing without checking anything.

The receipt header currently tells people to delete the receipt to press again. For a self-removed project,
the header says to restore those files instead. Someone who still deletes the receipt by hand bypasses the
refusal. This design accepts that.

A second press carries the earlier removals forward in the new receipt, as it does for `[[remove]]`, even
with `--keep-press`. Files already deleted and blocks already cut are then not errors. After `--keep-press`, a listed
path can be out of date because the file was renamed. A second press refuses before any write and names that path.

## `press verify` and self-removal

- **In a template (no receipt), with removal on:** check both outcomes. First check the uncut files, as today, which is
  what `--keep-press` produces. Then apply the removal in the private copy, as `[[remove]]` already is, and check
  again, including the search for leftover calls. `press verify` runs no commands, so it reports regenerated files as
  not checked.
- **Leftover calls** fail `press verify`, with or without the table, because `press rebrand` would refuse the
  template. This repository's own CI runs the new `press` on blueprints that have no table yet, so it adds
  `enabled = false` to its copies until they adopt the table.
- **With `enabled = false`:** check the uncut files only.
- **In a pressed project (receipt present), including the final check of a rebrand:** do not check the listed
  paths or markers. The rules file keeps the template's old paths, which a rename can make wrong.
- **`[[verify.ignore]]`** gets no special handling. An entry for text that is cut can use the existing `force = true`.

Passing `press verify` does not prove that the new project builds. Each blueprint's acceptance tests must do that.

## Checked against real removals

The design was compared on paper with two removals done by hand, `repo-ffwd` #35 (Python) and `coldwire` #58
(Rust). Nothing was run.

| Part of the removal | Covered by |
| --- | --- |
| Workflow, pinned requirements | `files` |
| Hook, recipes, `ci-local` steps, dependency line, entries on their own line in lists | `blocks` |
| Rules and stubs | Deleted automatically |
| `uv.lock` | `[[regenerate]]` |
| Entries sharing a line, such as `["target", "book", "press/stubs"]` | `blocks`, after the template puts each on its own line |
| Rust tests mixed with tests that stay, sharing helpers and imports | `files`, after the template moves them to their own file |
| Sentences that mention `press` among other things, numbered steps, table rows, JSON examples in Markdown | **Not covered** |

For the last row, the template must move the mention into its own paragraph, or reword it to be true for
both outcomes. Otherwise the new project keeps an outdated mention in its documentation.

A form that replaces text instead of cutting it would cover that row. It is left out because the template
would then hold two versions of each passage. It can be added later without breaking existing templates.

## Decisions

Made by the owner:

1. The `[self_remove]` table with a per-run override.
2. Removal is on by default, and a template must turn it off.

Made by the author and approved by the owner:

1. Leftover calls stop the run before any write, except in Markdown, where they warn.
2. `press verify` rehearses the removal.
3. The receipt is written before the rules file and stubs are deleted.
4. This is a major release, 8.0.0.
5. Markers cut text and cannot replace it.
6. `press rebrand` refuses in a self-removed project, even with `--force`. Deleting the receipt by hand bypasses that.
7. `--keep-press` still runs `[[remove]]` and `[[edit]]` rules.

Suggested by a reviewer and not adopted: replacing `files` with a flag on `[[remove]]`, and dropping `--remove-press`.
The owner had already accepted the table and the flags.

## Changes after approval

Three reviews of the implementation plan led to these changes:

1. `press verify` fails on leftover calls even without the table. The owner requires that it never passes when
   `press rebrand` would refuse.
2. The search also finds `press clean` and `press check-tools`, and matches `press` only as a whole word.
   `press rebrand` only warns.
3. `press` refuses if a new name would create a marker from an ordinary comment, not only if it would change one.
4. `press` names the files it leaves in `press/` and warns about a required `press-verify` check.
5. This work starts after 7.1.0, which fixes the final check that self-removal relies on.
6. The search also finds `template-press` as the program, a version such as `template-press@7.1.0`, and `--` or global
   options before the command, as in `cargo run --bin press -- verify`. The documentation shows such calls, and a
   missed call would break the new project.
7. `press verify` and `press rebrand` refuse an `[[edit]]` or `[[regenerate]]` command that surely needs a file in `files`:
   an argument is its path, or a link to it, or a `sh -c` script surely fails without the file. The file is deleted
   before the command runs, so `press verify` would otherwise pass and `press rebrand` would fail. The same rule holds
   for files of `[[remove]]` rules. A file in `files` may also not come back, so a script that surely writes one is
   refused too.
8. A command that may need a deleted file, or may write a file in `files`, gives a warning, and the exit code does not
   change. Examples are `if`, `||`, `tools/*.sh`, `git show HEAD:tools/t.sh`, an argument with just the file's name, `-m` with
   a Python module, and everything in a script after an unknown program. `press verify --json` lists these in
   `command_warnings`. This is the owner's decision: a refusal would also stop commands that work. Limits: a path that is
   joined to a short option, as in `-fnotes.txt`, and a path that a program builds while it runs are not found.

## Compatibility and rollout

This is a major release, 8.0.0. The same command now deletes files that it used to keep, and public library types
gain fields. Templates that pin an older version are not affected.

Earlier versions reject the unknown table. Each blueprint therefore pins 8.0.0 and adds the table, markers, and
documentation edits in one pull request. That pull request must also change:

- acceptance tests that run `press verify` after pressing;
- setup skills that tell the user to run it;
- stub text that mentions it, such as the Rust blueprint's `post-init.md`;
- setup pages that make `press-verify` a required check, such as `docs/PROJECT_SETUP.md` in the Python and
  TypeScript blueprints.

## Tests

Written first, against small fixture templates:

- No rules file, no table, `enabled` true, and `enabled` false, each with no flag, `--keep-press`, and
  `--remove-press`.
- A leftover call in a hook, recipe, workflow, test, dependency, and reset output stops the run before any write.
  In Markdown it warns. In a regenerated or edited file it fails without a receipt.
- `press verify` fails on a leftover call, with or without the table. It passes exactly when `press rebrand` would
  accept the template.
- A name that would create a marker from an ordinary comment stops the run.
- A stub outside `press/stubs/` is kept. An uncommitted change to the rules file or a stub stops the run.
- A name that would rewrite a marker stops the run.
- An interruption at each point in step 5, followed by another `press rebrand`.
- The result has no listed file, marked block, rules file, or stub, and keeps source and receipt.
- A `[[regenerate]]` command sees files with the blocks already cut.
- Each marker error, each rule conflict, and untracked or modified files stop the run before any write.
- Markers in all three comment styles, with LF and CRLF endings. Prose that mentions a marker is kept.
- A failed regeneration and a failed final check leave no receipt. A failed deletion in step 5 leaves one.
- `rebrand --force` and `verify` in a self-removed project, before and after restoring the rules and stubs.
- `--keep-press` when a listed path is renamed, followed by `press verify`.
- `--dry-run` changes nothing.

## Left to the builder

Module layout, exact message wording, and receipt row names. Update `docs/reference/rules-reference.md`,
`docs/reference/cli-reference.md`, and the README.
