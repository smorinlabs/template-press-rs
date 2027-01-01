# Self-removal: `press rebrand` removes `press` from the new project

Status: proposed, awaiting owner approval. Based on `press` 7.0.0 (`8dc2dfb`).

## Intent

A project made from a template is not a template, so it does not need `press verify`. Today each new
project keeps the workflow, hook, recipe, dependency, rules, and stubs until someone deletes them by
hand. Four projects needed that cleanup. A template should be able to say, once, that `press` leaves.

## Goals

- A template turns self-removal on in `press/press-rules.toml`. The person running `press` can override
  it for one run.
- Everything the template lists or marks is gone from the new project: workflow, hook, recipe, dependency,
  tests. Lockfiles that the template rebuilds lose the dependency too.
- A run that fails leaves no receipt, as today.

## Non-goals

- Cleaning projects that were already pressed.
- Changing the blueprints. Each adopts the setting in its own pull request after the release.
- Removing text from files without comments, such as JSON. Reword the text so that it fits both outcomes. An
  `[[edit]]` rule can strip it, but that rule also runs with `--keep-press`. The reference must say so.
- Rewording text. Markers only cut whole lines. See "Checked against real removals".
- Fixing formatting. Template authors place markers so that the remaining text is well formatted.

It must never delete something the template did not list or mark.

## Approaches

| Approach | Trade-off |
| --- | --- |
| **A. Template setting plus per-run override (chosen by the owner)** | Needs a release and markers in each template. Nothing to remember per run. |
| B. Command-line flag only | Smaller, but forgetting the flag leaves `press verify` in the project. |
| C. Cleanup scripts in each blueprint | No release, but `press` refuses to delete its own rules file, and each script is maintained separately. |

## The setting

```toml
[self_remove]
enabled = true
files = [".github/workflows/press-verify.yml"]
blocks = ["lefthook.yml", "Justfile", "pyproject.toml", "AGENTS.md"]
```

| Key | Default | Meaning |
| --- | --- | --- |
| `enabled` | required | Whether `press rebrand` removes `press` when no flag is given. |
| `files` | none | Whole files to delete. |
| `blocks` | none | Files that contain marked sections to cut. |

Without the table, nothing changes. `files` is separate from `[[remove]]` because `[[remove]]` always
deletes, so `--keep-press` could not keep those files. Paths use the template's current names, have no
patterns, and are translated after a rename, as in the other rules.

`press` also deletes `press/press-rules.toml` and every `stub_file` under `press/` that a `[[reset]]` rule
names, for all platforms. These need no listing. It keeps `press/press-source.toml` and
`press/press-receipt.toml`, which record where the project came from.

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
- Nested, unclosed, or unopened markers are errors. So is a file in `blocks` without any marker, unless the
  receipt records that its blocks were already cut.

### Flags

| Flag on `press rebrand` | Effect |
| --- | --- |
| `--keep-press` | Skip self-removal, even with `enabled = true`. Markers stay in the files. `[[remove]]` and `[[edit]]` rules still run. |
| `--remove-press` | Remove, even with `enabled = false`. |

The flags cannot be combined. `--remove-press` without a `[self_remove]` table is an error, because
`press` would not know which wiring to remove. `--dry-run` lists every file and block to be removed.

## Order of work

1. **Before any write:** validate the table, files, and markers. Listed files must be tracked by Git with no
   uncommitted changes, even with `--allow-dirty`. No listed path may also be a `[[remove]]`, `[[reset]]`,
   or `[[regenerate]]` target. A `blocks` file may be an `[[edit]]` target. Control files are refused.
2. Rewrite, reset, and rename, as today.
3. **Delete `files` and cut `blocks`** in the existing removal step. This comes before `[[edit]]` and
   `[[regenerate]]`, so lockfiles are rebuilt without `press`. `files` join the existing removal plan and
   get its safety checks.
4. Run edits, regenerations, the search for leftover names, and the final `press verify` in a private copy.
   That check needs the rules and stubs, so they still exist here.
5. Write `press-source.toml`. **Delete the stubs and the rules file.** Then write the receipt.

The receipt is last, so an interrupted run never looks complete. A failure in step 5 prints the existing
instructions for restoring the files from Git.

## After self-removal

The receipt gains `self_removed = true` and lists the deleted files, stubs, and cut blocks. When it says so
and the rules file is missing:

- `press rebrand` refuses, even with `--force`. Running without the template's rules could rewrite protected
  names. The message lists the rules file and stubs to restore from Git, which lifts the refusal.
- `press verify` exits with `2` and says that `press` removed itself. A leftover call in CI then fails
  visibly instead of passing without checking anything.

The receipt header currently tells people to delete the receipt to press again. For a self-removed project,
the header says to restore those files instead. Someone who still deletes the receipt by hand bypasses the
refusal. This design accepts that.

A second press carries the earlier removals forward in the new receipt, as it does for `[[remove]]`, even
with `--keep-press`. Files already deleted and blocks already cut are then not errors.

## `press verify` and `[self_remove]`

- **In a template (no receipt):** validate the table, paths, and markers, so a mistake fails the template's own
  CI. Do not simulate the removal. The uncut files are what `--keep-press` produces, and removal only takes
  text away, so searching them covers both outcomes.
- **In a pressed project (receipt present), including the final check of a rebrand:** do not check the listed
  paths or markers. The rules file keeps the template's old paths, which a rename can make wrong.
- **Unused `[[verify.ignore]]` entries:** an entry for a path in `files` or `blocks` may match nothing. Otherwise
  an entry that the template needs would fail the final check after its text was removed.
- **Entries with a `line` number:** refuse them for a path in `blocks`, before any write. Cutting lines above
  one would make it point at the wrong line. Use `anchor` instead.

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

## Decisions made by the author, not yet by the owner

1. Markers cut text and cannot replace it.
2. `press rebrand` refuses in a self-removed project, even with `--force`.
3. Deleting the receipt by hand bypasses that refusal.
4. `--keep-press` still runs `[[remove]]` and `[[edit]]` rules.
5. `press verify` in a template checks the table and markers but does not simulate the removal.
6. Unused `[[verify.ignore]]` entries are allowed for listed paths, and `line` entries are refused.

## Compatibility

This is a minor release. Earlier versions reject the unknown table, so a template must pin the new version
before it adds `[self_remove]`.

## Tests

Written first, against small fixture templates:

- `enabled` true and false, each with no flag, `--keep-press`, and `--remove-press`.
- The result has no listed file, marked block, rules file, or stub, and keeps source and receipt.
- A `[[regenerate]]` command sees files with the blocks already cut.
- Each marker error, each rule conflict, and untracked or modified files stop the run before any write.
- Markers in all three comment styles, with LF and CRLF endings. Prose that mentions a marker is kept.
- A failed regeneration, a failed final check, and a failed deletion leave no receipt.
- `rebrand --force` and `verify` in a self-removed project, before and after restoring the rules and stubs.
- `--keep-press` when a listed path is renamed, followed by `press verify`.
- A `[[verify.ignore]]` entry inside a cut block, for both outcomes, and one with `line`.
- `--dry-run` changes nothing.

## Left to the builder

Module layout, exact message wording, and receipt row names. Update `docs/reference/rules-reference.md`,
`docs/reference/cli-reference.md`, and the README.
