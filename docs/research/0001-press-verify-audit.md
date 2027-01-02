# Does `press verify` do what it should?

Date: 2027-01-01. Checked at `e4f2e3b` (`press` 7.0.1) on macOS ARM64. No code was changed.

## Question

What does `press verify` promise, what does it check, what does it miss, and when does it fail wrongly?

## Answer

**Mostly, with these gaps.** `press verify` is good at its narrow job: finding old names that a press would
leave behind. It caught them in text, file names, folder names, hidden files, binary files, and link targets. It
never changed the repository it checked, and it did not wrongly fail any of the three real templates.

Two things are weaker than the documentation suggests:

1. **A pass does not mean that the template can be pressed, or that the new project works.** `press verify` skips
   checks that `press rebrand` makes before it writes. It never runs `[[edit]]` rules and does not say so. It
   tries only one made-up identity, which has the same shape as the template's own. On the real TypeScript
   template, a one-word project name with the template's own default answers fails after 195 paths have changed. Another
   valid set of answers passed every check and produced a project with 10 failing tests.
2. **The last check in `press rebrand` is weaker than `press verify`.** It can print
   `verified: no identity leftovers` and write a receipt while old names remain. `press verify` catches the same
   names in the template. This matters most for the planned self-removal, which trusts that last check.

Fix first: F1 together with the first half of F4, then F2 and F3. See [Findings](#findings).

## How it works

`press verify` does the following:

1. It copies every file that Git lists, tracked or untracked but not ignored, into a private folder.
2. It makes up a new identity from a hash of the old one. Names that were equal stay equal.
3. It rewrites and renames, writes `[[reset]]` stubs, and applies `[[remove]]` rules. It runs no commands.
4. It searches the result for the old names, and applies `[[verify.ignore]]`.

`press rebrand` runs a different search for the old names first. Then `pressed_tree_fails_verify`
(`crates/cli/src/rebrand_cmd.rs:955`) runs `press verify` on a copy of the new project, with the **new** names as the
names to look for. This report calls that step the **final gate**.

## Promises, code, and tests

"Holds" means that the experiments below agree with the promise. `docs/adr/` and `docs/design/` make no promises about
`press verify`. Test names without a file are in `crates/cli/tests/press_cli.rs`.

| #   | Promise and source                                                                                             | Code                                      | Test                                                        | Result                                                    |
| --- | -------------------------------------------------------------------------------------------------------------- | ----------------------------------------- | ----------------------------------------------------------- | --------------------------------------------------------- |
| P1  | Presses a private copy to a made-up identity (README, CLI reference)                                           | `synthesize.rs:1008`, `verify_cmd.rs:626` | `synthesize_*` unit tests, `verify_clean_json_failures_…`   | Holds, for one identity only (F4)                         |
| P2  | "Your repository is not changed" (CLI reference)                                                               | `sandbox.rs`, `OwnedSandbox`              | No test asserts it for `verify`                             | Holds in all 131 fixtures and 12 real runs                |
| P3  | "Reports any old names that survive" (README)                                                                  | `verifier.rs:983`                         | `verifier_scans_content_paths_symlinks_binaries_…`          | Mostly. Gaps: F8, F9                                      |
| P4  | Always searches app, package, repository, and owner names, and declared optional names (rules reference)       | `verify_config.rs:32`                     | `parse_verify_config_…`                                     | Holds                                                     |
| P5  | Searches `author` and `email` only when listed in `extra_fields` (rules reference)                             | `verify_config.rs:226`                    | `parse_verify_config_…` (parsing only)                      | Holds, but disagrees with `press rebrand` (F8)            |
| P6  | Never runs `[[regenerate]]`, and lists the files it could not check (README)                                   | `pathing.rs:366`, `verify_cmd.rs:789`     | `verify_covers_content_findings_…`                          | Holds. `--quiet` hides the list (F5)                      |
| P7  | Skips `uv.lock`, `bun.lock`, `package-lock.json`, `pnpm-lock.yaml` when a rule rebuilds them (rules reference) | `pathing.rs:22`                           | `verify_covers_content_findings_…`                          | Holds, but the list omits `Cargo.lock` (F11)              |
| P8  | Runs "without running commands" (architecture page)                                                            | `verify_cmd.rs:626`                       | No test                                                     | Holds, but skipped `[[edit]]` rules are not reported (F3) |
| P9  | Searches `extra_exclude_files`, but not `verify_ignore` (rules reference)                                      | `inventory.rs:1799`                       | `inventory.rs` unit tests                                   | Holds. Skips are silent (F5)                              |
| P10 | Does not report `keep_names` (rules reference)                                                                 | `matcher.rs`, `verifier.rs:688`           | `verify_clean_json_failures_…`                              | Holds                                                     |
| P11 | `[[verify.ignore]]` accepts a leftover, and an unused entry fails (rules reference)                            | `ignores.rs:170`, `verify_config.rs:105`  | `apply_ignores_pins_occurrences_…`                          | Partly (F7)                                               |
| P12 | `equal_fields = "error"` fails the check (rules reference)                                                     | `verify_cmd.rs:560`                       | `verify_covers_cargo_ignores_equal_fields_…`                | Holds                                                     |
| P13 | Unknown tables and keys are errors                                                                             | `verify_config.rs:105`, `rules.rs`        | `parse_verify_config_…`                                     | Holds                                                     |
| P14 | `substring_fields` finds names inside longer words (rules reference)                                           | `matcher.rs:51`                           | `glued_matches_only_in_substring_mode`                      | Covered by the test. No experiment here                   |
| P15 | Exit codes `0`, `1`, `2` (README)                                                                              | `verify_cmd.rs:39`                        | Several                                                     | Holds, except an ambiguous ignore (F7)                    |
| P16 | `--json` for scripts (README)                                                                                  | `verify_cmd.rs:766`                       | `verify_and_version_print_json`                             | Exit code `2` prints no JSON (F10)                        |
| P17 | Refuses the wrong `press-source.toml`, and checks `origin` (README)                                            | `verify_cmd.rs:100`                       | `verify_clean_json_failures_…`                              | Holds                                                     |
| P18 | The new project must pass `press verify` before it gets a receipt (README)                                     | `rebrand_cmd.rs:955`                      | `rebrand_covers_…_verify_gate`, only through `equal_fields` | Runs, but looks for the wrong names (F1)                  |
| P19 | "A new file can't quietly break the template" in CI (README)                                                   | All of the above                          | No test                                                     | **Does not hold** (F2, F3)                                |
| P20 | Names inside longer words are not always reported (README, Limits)                                             | `matcher.rs:51`                           | `glued_matches_only_in_substring_mode`                      | Holds as a stated limit                                   |

## Experiments on small templates

There were 131 fixture templates, each with one planted change. For each, `press verify` ran with 7.0.1, 6.1.0, and 5.0.0,
with and without `--json`. In most cases `press rebrand` then ran for comparison. 7.0.1 and 6.1.0 printed the same text in
every case. 5.0.0 gave the same exit code in every case.

### Caught, as it should be

| Planted mistake                                                                        | Exit code |
| -------------------------------------------------------------------------------------- | --------- |
| Old name in the text of an excluded file, including a hidden one                       | `1`       |
| Old name in a file name or folder name                                                 | `1`       |
| Old name in a binary file or a Latin-1 text file, tracked or untracked                 | `1`       |
| Link that points outside the repository, with the old name in its target               | `1`       |
| `AcmeWidget`, `acme.widget`, `Acme Widget`, `acmewidget`, `ACMEWIDGET`, `acme--widget` | `1`       |
| `ACME_WIDGET_HOME` or `AcmeWidgetClient`, which extend the name                        | `1`       |
| Old name in a `[[reset]]` stub                                                         | `1`       |
| Unused `[[verify.ignore]]`, or one whose `line` moved                                  | `1`       |
| `[[reset]]` with a missing `stub_file`, or for a file that is not excluded             | `2`       |
| `[[remove]]` of a missing file                                                         | `2`       |
| Any wrong name in `press-source.toml`, or no such file                                 | `2`       |
| Unknown key or table, or a `keep_names` entry equal to an identity name                | `2`       |

### Passed, as it should

A correct template passed. So did templates with old names in hidden files, untracked text files, and links inside the
repository, because `press` rewrites those. An already pressed repository passed once `origin` pointed at the new repository.
With the old `origin` it exits with `2`, as documented. A missing, SSH, or GitLab `origin` and a detached `HEAD` also passed.

### Passed, but should not have, or not silently

| Planted mistake                                                                | `verify`                    | `rebrand`           | Finding           |
| ------------------------------------------------------------------------------ | --------------------------- | ------------------- | ----------------- |
| Excluded file that no rule handles                                             | `0`                         | `2`                 | F2                |
| `[[reset]]` of a missing or untracked file                                     | `0`                         | `2`                 | F2                |
| `[[edit]]` with a missing file or a missing program                            | `0`                         | `2`                 | F2, F3            |
| `[[edit]]` with a wrong `expect`, or one that writes an old name               | `0`                         | `1`                 | F3                |
| `[[regenerate]]` command that fails                                            | `0`, and the file is listed | `1`                 | Documented        |
| Author name in an excluded folder                                              | `0`                         | `1`                 | F8                |
| `[[remove]]` of a source file that the program needs                           | `0`                         | `0`, project broken | Outside its scope |
| Code that builds the package name from the repository name (case `coupled`)    | `0`                         | `0`, project broken | F4                |
| UTF-16 file with an old name                                                   | `0`                         | `0`, old name kept  | F9                |
| `acme-widgets`, `myacme_widget`, `acme%2Dwidget`, a name split by a line break | `0`                         | `0`, old name kept  | F9                |
| Git-ignored file inside a folder that gets renamed, such as `__pycache__`      | `0`                         | `2`                 | F2, local only    |
| Git-ignored file with an old name, elsewhere                                   | `0`                         | `0`, file kept      | By design         |

## Real templates

Fresh clones of each template's `main`, and of the commits that this repository's CI pins:

| Template              | Commit    | 7.0.1 | 6.1.0 | Files listed as not checked            | `[[edit]]` rules not mentioned |
| --------------------- | --------- | ----- | ----- | -------------------------------------- | ------------------------------ |
| `py-launch-blueprint` | `4d12065` | `0`   | `0`   | `uv.lock`, `bun.lock`, a help snapshot | 2                              |
| `ts-launch-blueprint` | `2c02edf` | `0`   | `0`   | `pnpm-lock.yaml`                       | 3                              |
| `rs-launch-blueprint` | `dee7d10` | `0`   | `0`   | `Cargo.lock`                           | 4                              |

All 12 runs passed, and no clone changed. Two printed warnings about correct templates: the TypeScript one about the name in
`package.json`, and the Rust one, at the pinned commit, about an unused `keep_names` entry. An independent search of the pressed projects found no
unexpected old name. The names it did find were deliberate references to other `smorinlabs` projects.

### `press verify` compared with real presses

Each answer set was pressed into a copy, then built and tested.

| Template   | Answers                                                   | `verify` | `rebrand`              | Build   | Tests         |
| ---------- | --------------------------------------------------------- | -------- | ---------------------- | ------- | ------------- |
| Python     | Not pressed                                               | `0`      | —                      | —       | 549 passed    |
| Python     | A: same shape as the template                             | `0`      | `0`                    | Passed  | 539 passed    |
| Python     | B: `zephyr`, repository `zephyr-service-monorepo`         | `0`      | `0`                    | Passed  | 539 passed    |
| TypeScript | Not pressed                                               | `0`      | —                      | Passed  | 1,080 passed  |
| TypeScript | A: same shape                                             | `0`      | `0`                    | Passed  | 1,053 passed  |
| TypeScript | B: app `zephyrapp`, command `zephyrctl`                   | `0`      | `0`                    | Passed  | **10 failed** |
| TypeScript | E: app and command both `zephyrapp`                       | `0`      | **`1`, after writing** | —       | —             |
| TypeScript | F: app `zephyr_ctl`, command `zephyr-ctl`                 | `0`      | `0`                    | Passed  | 1,053 passed  |
| TypeScript | G: every name `zephyr`                                    | `0`      | **`1`, after writing** | —       | —             |
| Python     | G: every name `zephyr`                                    | `0`      | `0`                    | Not run | Not run       |
| Rust       | A: same shape, Cargo's download cache incomplete          | `0`      | **`1`, after writing** | —       | —             |
| Rust       | A: same shape, after `cargo fetch --locked`               | `0`      | `0`                    | Passed  | 230 passed    |
| Rust       | B: package `zephyr`, repository `zephyr-service-monorepo` | `0`      | `2`, nothing written   | —       | —             |
| Rust       | C: `zephyr_svc`, repository `zephyr-svc`                  | `0`      | `0`                    | Passed  | 230 passed    |

TypeScript B, E, and F differ only in `app_name` and `cli_name`, so those two names cause the difference. The pressed
projects have fewer tests than the template because the templates remove some tests. Rust was not tested unpressed.

The first Rust A press failed because the template rebuilds `Cargo.lock` with `cargo update --workspace --offline`, and one
package was missing from the local cache. The unpressed template failed the same way, so this is a limit of the template's rule,
not of `press`. It still means that a pass from `press verify` can be followed by a press that fails after writing.

## Findings

Every finding in this section was reproduced. The names in parentheses are cases in the
[reproduction script](#reproduce).

| #   | Severity | Finding                                                            | Affects self-removal |
| --- | -------- | ------------------------------------------------------------------ | -------------------- |
| F1  | High     | `press rebrand` reports "verified" while old names remain          | **Yes, directly**    |
| F2  | High     | `press verify` skips checks that stop `press rebrand`              | Yes                  |
| F3  | High     | `[[edit]]` rules are never run, and nothing says so                | Yes                  |
| F4  | High     | One made-up identity hides answers that break                      | Yes                  |
| F5  | Medium   | A pass does not show everything that was skipped                   | Yes                  |
| F6  | Medium   | A template with a Git submodule always fails                       | No                   |
| F7  | Medium   | `[[verify.ignore]]` accepts bad entries and can hide new leftovers | No                   |
| F8  | Medium   | Author and email leftovers pass `verify` but fail `rebrand`        | No                   |
| F9  | Low      | Some spellings and encodings are missed                            | Yes, slightly        |
| F10 | Low      | `--json` prints nothing when the exit code is `2`                  | Yes, slightly        |
| F11 | Low      | Documentation is incomplete or out of date                         | No                   |

### F1. `press rebrand` reports "verified" while old names remain (high)

**Reproduce:** cases `camel`, `binary`, and `dist`. Each time `press verify` exits with `1` on the template. `press rebrand`
then exits with `0`, writes a receipt, and prints `verified: no identity leftovers`.

**Missed by `press rebrand`:**

- other spellings, such as `AcmeWidget` and `acmewidget`
- binary and Latin-1 files
- tracked files in `dist/`, `build/`, `node_modules/`, and `.venv/`

**Cause:** the search for old names is a different, weaker one.

- It uses the rewriter's own matching rules (`crates/core/src/rebrand/substitutions.rs:1438`), so what the rewriter cannot
  see, the search cannot see. The stub and regeneration searches beside it use the stricter `Paranoid` matching.
- It skips files that are not UTF-8 (`crates/core/src/rebrand/doctor.rs:365`).
- It skips the built-in excluded folders (`crates/core/src/rebrand/inventory.rs:1778`).

The final gate does use the strict search, but only for the new names (`crates/cli/src/rebrand_cmd.rs:988`).

**Effect:** the README says "`press` scans the result for the old names. If it finds any, it exits with an error". A template
that runs `press verify` in CI is mostly protected. A repository pressed without that is not.

**Fix:** in `pressed_tree_fails_verify`, also run `verifier::scan` with the original identity. Apply the same `keep_names`,
`verify_ignore`, and `[[verify.ignore]]` settings. Decide how to treat a new name that contains the old one, such as
`acme-widget-pro`. Add a test for each missed case.

### F2. `press verify` skips checks that stop `press rebrand` (high)

**Reproduce:** cases `unhandled`, `reset`, and `edit-missing`. `press verify` exits with `0`, and `press rebrand` exits with `2`
for every user of the template. Nothing is written, so no project is damaged.

**Cause:** `press rebrand` checks the rules before writing (`crates/cli/src/rebrand_cmd.rs:1576`). `press verify` calls none
of those checks. `press rebrand --dry-run` does, and catches all three.

**Effect:** the README says to run `press verify` in CI "so a new file can't quietly break the template". Adding one file name
to `extra_exclude_files` does exactly that.

**Fix:** run the same checks in `press verify`. Keep the uncommitted-changes check out of it, because people run `press verify`
while editing. Case `ignored-file` is different: an ignored
`__pycache__` stops the rename, but only in a folder where the program has run, so a CI checkout is not affected.

**Workaround until then:** also run `press rebrand --dry-run` with sample answers in CI.

### F3. `[[edit]]` rules are never run, and nothing says so (high)

**Reproduce:** case `edit-expect`. `press verify` prints a plain pass. `press rebrand` exits with `1` after it has rewritten files.

**Cause:** the private press (`crates/cli/src/verify_cmd.rs:626`) has no edit step. That is right, because it must not run
commands. But neither the text output, the JSON, the README, nor the rules reference mentions it. They mention only
`[[regenerate]]`. All three real templates have `[[edit]]` rules.

**Fix:** list each one, for example `not verified (command not run): package.json — [[edit]] rule`, and add it to the JSON. With
F2, a missing file or program is caught too. A wrong `expect` can only be found by running the command, so the
documentation should say that.

### F4. One made-up identity hides answers that break (high)

**The template's own defaults fail.** The setup guide of `ts-launch-blueprint` (`.claude/skills/new-ts-project/SKILL.md`) builds the
other names from the repository name. For a one-word name such as `zephyr`, all four names are then equal. That is answer set G:

```toml
[answers]
author = "Jane Dev"
email = "jane@example.com"
owner = "janedev"
package_name = "zephyr"
repo_name = "zephyr"
app_name = "zephyr"
cli_name = "zephyr"
display_name = "Zephyr"
```

**Reproduce:** press a copy of the template at `2c02edf` with these answers. `press verify` and `press rebrand --dry-run` pass. The real
run then exits with `1`, and 195 paths have changed. The message is wrong as well:

```text
error: 167 undeclared name(s) contain a declared npm_name or cli_name; nothing written, no receipt.
```

**Cause of G and E:** the final gate treats the new names as the names to look for. It therefore objects to correct new names such as
`zephyr-core`, because they contain `zephyr`. This is the same design choice that causes F1. The "nothing written" text is true for the
private copy, but not for the project.

**A second case passes everything and is broken.** Answer set B changes three lines of G:

```toml
repo_name = "zephyr-service-monorepo"
app_name = "zephyrapp"
cli_name = "zephyrctl"
```

`press verify`, `press rebrand`, and the build all pass. Then `npx vitest run` reports 10 failed tests. The setup guide lists
`app_name` and `cli_name` as separate names with separate formats, so these answers are allowed.

**Cause of B:** the template's names are `ts_projects` and `ts-projects`, which differ only in the separator. Its code builds the
prefix of its environment variables from `cli_name`, but the written-out variable names follow `app_name`. In the new project
the documentation says `ZEPHYRAPP_LOG_LEVEL`, and the program reads `ZEPHYRCTL_LOG_LEVEL`. This is a bug in the template. `press verify`
cannot show it, because the made-up identity keeps the template's shape (`crates/core/src/rebrand/synthesize.rs:303`, `:1008`).

**Rust B** is refused before writing, because the template has no `[identity.cargo_names]` and its names have different shapes.

**Fix, in four parts:**

1. Stop the final gate from objecting to correct new names, or run that check on the planned names before writing. Looking for the
   original names instead, as F1 proposes, may solve both.
2. Correct the "nothing written" text when the final gate prints it.
3. Press more made-up identities with other shapes: one in which names that only look related become unrelated, and one in which they
   become equal. The first should expose Rust B, and the second E and G. Neither can expose TypeScript B, because no old name
   survives there.
4. Say in the README that a pass does not prove that the project builds. Each template's CI should press a copy with differently
   shaped answers, then build and test it. Only that finds TypeScript B, which the template itself has to fix.

### F5. A pass does not show everything that was skipped (medium)

| Skipped                                           | Shown in text                                          | Shown in JSON |
| ------------------------------------------------- | ------------------------------------------------------ | ------------- |
| Files that a `[[regenerate]]` rule rebuilds       | Yes, but not with `--quiet`                            | Yes           |
| `[[edit]]` rules                                  | No                                                     | No            |
| Everything that matches `verify_ignore`           | No                                                     | No            |
| The final gate's own list, during `press rebrand` | No, it is discarded on success (`rebrand_cmd.rs:1001`) | —             |

**Reproduce:** case `vignore`. Case `vignore-src`, with `verify_ignore = ["src"]`, also gives a plain pass, although no source file is searched.

**Fix:** print one line for each group with a count, and include the same groups in the JSON. Print the final gate's list after
`press rebrand`.

### F6. A template with a Git submodule always fails (medium, false alarm)

**Reproduce:** case `submodule`. `press verify` exits with `1` and prints `unavailable submodule (could not verify)`.
`press rebrand` exits with `0`. Neither `verify_ignore` nor `extra_exclude_dirs` helps, and no documentation mentions it.

**Cause:** the copy always puts a placeholder where the submodule was (`crates/core/src/rebrand/sandbox.rs:166`), and that always
counts as a failure (`crates/cli/src/verify_cmd.rs:760`).

**Fix:** list submodules as not checked, or let `verify_ignore` accept them. Document the choice.

### F7. `[[verify.ignore]]` accepts bad entries and can hide new leftovers (medium)

| Problem                                                                                                                                | Evidence                                                   |
| -------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------- |
| An entry without `anchor` hides a different leftover in the same file, as long as there is only one.                                   | Cases `ignore` and `ignore-new-text` both pass.            |
| `force = true` with no `file`, an unknown `field`, or a wrong path is accepted. The reference says `file` is required.                 | Case `force`.                                              |
| Two matches for one entry give exit code `2` and no list of leftovers, although old names were found.                                  | Case `ambiguous`, `crates/core/src/rebrand/ignores.rs:223` |
| The example in the rules reference cannot be pressed. It excludes `vendor/legacy.py` and ignores it, and `press rebrand` then refuses. | Case `ignore`, which has the same form.                    |

**Fix:** reject a missing `file`, an unknown `field`, and `line = 0` in `parse_ignore`
(`crates/core/src/rebrand/verify_config.rs:105`). Recommend `anchor` in the reference, and correct the example. Return `1` for
two matches, and list them.

### F8. Author and email leftovers pass `verify` but fail `rebrand` (medium)

**Reproduce:** case `author`. An author name in an excluded folder passes. `press rebrand` rewrites the files, then exits with `1`.

**Cause:** `press verify` leaves these fields out by default (`crates/core/src/rebrand/verify_config.rs:32`). `press rebrand`
always searches for them. The rules reference documents the first half only.

**Fix:** search for both by default. Otherwise, print a note when they are left out. Searching by default can make a template
that passes today fail, so call it out in the release notes.

### F9. Some spellings and encodings are missed (low)

**Reproduce:** cases `utf16` and `plural`. UTF-16 files are neither rewritten nor reported. That matters mostly for Windows
resource files. Plurals and names inside longer words are a documented limit, and `substring_fields` can find them. Compressed
files, `acme%2Dwidget`, and names split across lines are also missed.

**Fix:** report UTF-16 files as not checked, or decode them. Leave the rest, and name it in the README's Limits.

### F10. `--json` prints nothing when the exit code is `2` (low)

**Reproduce:** case `json`, which prints `0` bytes. `fail` (`crates/cli/src/verify_cmd.rs:39`) writes only to standard error.
**Fix:** print `{"verified": false, "error": "…"}`.

### F11. Documentation is incomplete or out of date (low)

- The README's CI example pins `template-press==6.1.0`. **This is harmless today.** 6.1.0 and 7.0.1 gave the same result in
  every fixture and real template. Update it anyway, and let the release update it automatically.
- The rules reference omits `Cargo.lock` from the files that are skipped when a rule rebuilds them.
- `origin` must match the owner's exact letter case, and a clone of a fork fails with exit code `2`. Neither is documented.
  GitHub's own pull request checkouts are not affected.

### Suspected, not confirmed

- A link inside an `extra_exclude_dirs` folder was rewritten, although the folder was excluded. This may be intended, to keep
  links working.
- F6 and issues #41, #42, and #43 may behave differently on Windows. Only macOS was tested.

## Known issues

| Issue                                                  | Relation to this report                                                                                                       |
| ------------------------------------------------------ | ----------------------------------------------------------------------------------------------------------------------------- |
| #40, same package name but a new repository name       | Reproduced, case `issue40`. `press verify` passes and `press rebrand` exits with `1` after writing. It is another case of F4. |
| #41, #42, Windows link types in the private copy       | Not tested.                                                                                                                   |
| #43, a link changed by another process during the copy | Not tested.                                                                                                                   |

## What this means for self-removal

The design on `feat/self-remove` removes `press` after the search for leftover names and the final gate pass. Once `press` is
gone, the new project has no tool to find what they missed.

1. **Fix F1 before 8.0.0.** Otherwise `press` can leave old names, report success, and then remove itself.
2. **Fix F3 and F5 in the same release.** After removal, the output and the receipt are the only record of what was not checked.
3. **Do not describe the final gate as proof that the project works.** TypeScript B passes it with 10 failing tests. The design
   already says that `press verify` does not prove that the project builds.
4. **Fix F4, parts 1 and 2.** Otherwise a correct new project can be refused after the removal step has deleted files, with a message that
   says nothing was written.
5. **Fix F10 with it.** The design makes `press verify` exit with `2` in a project that removed `press`. Under `--json` that prints nothing.

## Missing tests

No test covers these:

- `press verify` leaves the repository unchanged
- skipped `[[edit]]` rules, and skips through `verify_ignore`
- the rule problems in F2, when found by `press verify`
- old names that the final gate should find after a press
- UTF-16 files
- a template pressed with differently shaped answers

## Reproduce

The script covers the findings on small templates. The full set of 131 fixtures was a temporary harness and is not kept.
F4 needs a clone of the real template, as described there.

Save the script as `repro.sh`, then run it with the path of a `press` program and an existing, empty folder:

```bash
git clone https://github.com/smorinlabs/template-press-rs.git audited
git -C audited checkout e4f2e3b
(cd audited && cargo build --locked -p template-press-cli --bin press)
PRESS="$PWD/audited/target/debug/press" W="$(mktemp -d)" bash repro.sh
```

Each line shows the exit codes of `press verify`, `press rebrand --dry-run`, and `press rebrand`, and how often
`press rebrand` printed `verified: no identity leftovers`.

```bash
set -u; export PYTHONDONTWRITEBYTECODE=1
g() { git -C "$1" -c user.name=t -c user.email=t@t "${@:2}"; }
mk() {  # mk NAME: a small correct template in $W/NAME
  d="$W/$1"; mkdir -p "$d/src/acme_widget" "$d/press"
  git init -q -b main "$d"
  g "$d" remote add origin https://github.com/acme-labs/acme-widget.git
  printf '[project]\nname = "acme-widget"\nversion = "1.2.3"\nauthors = [{ name = "Ann Smith", email = "ann@acme.test" }]\n\n[project.scripts]\nacmectl = "acme_widget.cli:main"\n' > "$d/pyproject.toml"
  printf '# acme-widget\n\nhttps://github.com/acme-labs/acme-widget\nRun `acmectl`.\n' > "$d/README.md"
  printf 'NAME = "acme-widget"\n' > "$d/src/acme_widget/__init__.py"
  printf 'from acme_widget import NAME\n\ndef main():\n    print(NAME)\n' > "$d/src/acme_widget/cli.py"
  printf '[identity]\npackage_name = "acme_widget"\nrepo_name = "acme-widget"\napp_name = "acmectl"\nauthor = "Ann Smith"\nemail = "ann@acme.test"\nowner = "acme-labs"\n' > "$d/press/press-source.toml"
}
printf '[answers]\npackage_name = "orbit_tools"\nrepo_name = "%s"\napp_name = "orbit"\nauthor = "Jane Dev"\nemail = "jane@example.com"\nowner = "janedev"\n' orbit-tools > "$W/a.toml"
try() {  # try NAME [ANSWERS]
  g "$d" add -A; g "$d" commit -qm x
  "$PRESS" verify --target "$d" > "$d.v" 2>&1; v=$?
  "$PRESS" rebrand --target "$d" --config "$W/${2:-a.toml}" --dry-run > "$d.n" 2>&1; n=$?
  "$PRESS" rebrand --target "$d" --config "$W/${2:-a.toml}" > "$d.r" 2>&1; r=$?
  echo "$1: verify=$v dry-run=$n rebrand=$r $(grep -c '^verified: no identity leftovers' "$d.r") verified-line(s)"
}
R=press/press-rules.toml
mk control;      try control
mk unhandled;    echo plain > "$d/keep.txt"; printf '[rules]\nextra_exclude_files = ["keep.txt"]\n' > "$d/$R"; try unhandled
mk reset;        printf '[[reset]]\nfile = "CHANGELOG.md"\nstub = "x"\n' > "$d/$R"; try reset
mk edit-missing; printf '[[edit]]\nfile = "v.txt"\ncommand = ["true"]\nexpect = "1"\n' > "$d/$R"; try edit-missing
mk edit-expect;  echo 9 > "$d/v.txt"; printf '[[edit]]\nfile = "v.txt"\ncommand = ["true"]\nexpect = "1"\n' > "$d/$R"; try edit-expect
mk author;       mkdir "$d/vendor"; echo 'Ann Smith' > "$d/vendor/a.txt"; printf '[rules]\nextra_exclude_dirs = ["vendor"]\n' > "$d/$R"; try author
mk camel;        echo 'AcmeWidget acmewidget' > "$d/f.txt"; try camel
mk binary;       printf '\377 acme-widget' > "$d/f.bin"; try binary
mk utf16;        printf acme-widget | iconv -f UTF-8 -t UTF-16LE > "$d/f.txt"; printf '\377\376' | cat - "$d/f.txt" > "$d/u.txt"; rm "$d/f.txt"; try utf16
mk plural;       echo 'acme-widgets' > "$d/f.txt"; try plural
mk vignore;      echo 'acme-widget' > "$d/f.txt"; printf '[rules]\nextra_exclude_files = ["f.txt"]\nverify_ignore = ["f.txt"]\n' > "$d/$R"; try vignore
mk removed;      printf '[[remove]]\nfile = "src/acme_widget/cli.py"\nreason = "r"\n' > "$d/$R"; try removed; PYTHONPATH="$d/src" python3 -c 'import orbit_tools.cli' 2>&1 | tail -1
mk force;        printf '[[verify.ignore]]\nfield = "app_nme"\nforce = true\n' > "$d/$R"; try force
mk ignore;       echo 'acme-widget: credit' > "$d/k.txt"
printf '[rules]\nextra_exclude_files = ["k.txt"]\n[[verify.ignore]]\nfield = "repo_name"\nfile = "k.txt"\n[[verify.ignore]]\nfield = "package_name"\nfile = "k.txt"\n' > "$d/$R"
try ignore;      echo 'install acme-widget now' > "$d/k.txt"; try ignore-new-text
mk dist;         mkdir "$d/dist"; echo acme-widget > "$d/dist/f.txt"; try dist
mk submodule;    git init -q "$W/dep"; echo x > "$W/dep/a"; g "$W/dep" add -A; g "$W/dep" commit -qm x
git -C "$d" -c protocol.file.allow=always submodule add -q "$W/dep" vendor/dep; try submodule
mk json;         printf '[rules]\ntypo = 1\n' > "$d/$R"; "$PRESS" verify --target "$d" --json 2> /dev/null | wc -c
mk ignored-file; echo '__pycache__/' > "$d/.gitignore"; mkdir "$d/src/acme_widget/__pycache__"; echo x > "$d/src/acme_widget/__pycache__/x.pyc"; try ignored-file
mk vignore-src;  printf '[rules]\nverify_ignore = ["src"]\n' > "$d/$R"; printf '\377acme-widget' > "$d/src/x.bin"; try vignore-src
mk ambiguous;    printf 'acme-widget\nacme-widget\n' > "$d/k.txt"
printf '[rules]\nextra_exclude_files = ["k.txt"]\n[[verify.ignore]]\nfield = "repo_name"\nfile = "k.txt"\n' > "$d/$R"; try ambiguous
mk coupled;      printf 'import importlib\nfrom acme_widget import NAME\n\ndef main():\n    importlib.import_module(NAME.replace("-", "_"))\n' > "$d/src/acme_widget/cli.py"
sed 's/"orbit-tools"/"orbit-suite"/' "$W/a.toml" > "$W/b.toml"; try coupled b.toml
PYTHONPATH="$d/src" python3 -c 'import orbit_tools.cli as c; c.main()' 2>&1 | tail -1
mk issue40;      sed 's/"orbit_tools"/"acme_widget"/' "$W/a.toml" > "$W/c.toml"; try issue40 c.toml
```

Expected output:

```text
control: verify=0 dry-run=0 rebrand=0 1 verified-line(s)
unhandled: verify=0 dry-run=2 rebrand=2 0 verified-line(s)
reset: verify=0 dry-run=2 rebrand=2 0 verified-line(s)
edit-missing: verify=0 dry-run=2 rebrand=2 0 verified-line(s)
edit-expect: verify=0 dry-run=0 rebrand=1 0 verified-line(s)
author: verify=0 dry-run=0 rebrand=1 0 verified-line(s)
camel: verify=1 dry-run=0 rebrand=0 1 verified-line(s)
binary: verify=1 dry-run=0 rebrand=0 1 verified-line(s)
utf16: verify=0 dry-run=0 rebrand=0 1 verified-line(s)
plural: verify=0 dry-run=0 rebrand=0 1 verified-line(s)
vignore: verify=0 dry-run=0 rebrand=0 1 verified-line(s)
removed: verify=0 dry-run=0 rebrand=0 1 verified-line(s)
ModuleNotFoundError: No module named 'orbit_tools.cli'
force: verify=0 dry-run=0 rebrand=0 1 verified-line(s)
ignore: verify=0 dry-run=2 rebrand=2 0 verified-line(s)
ignore-new-text: verify=0 dry-run=2 rebrand=2 0 verified-line(s)
dist: verify=1 dry-run=0 rebrand=0 1 verified-line(s)
submodule: verify=1 dry-run=0 rebrand=0 1 verified-line(s)
0
ignored-file: verify=0 dry-run=2 rebrand=2 0 verified-line(s)
vignore-src: verify=0 dry-run=0 rebrand=0 1 verified-line(s)
ambiguous: verify=2 dry-run=2 rebrand=2 0 verified-line(s)
coupled: verify=0 dry-run=0 rebrand=0 1 verified-line(s)
ModuleNotFoundError: No module named 'orbit_suite'
issue40: verify=0 dry-run=0 rebrand=1 0 verified-line(s)
```

## Recommendation

Fix in this order:

1. **F1, with F4 parts 1 and 2.** They are the same step, the final gate. Today it can approve a project that still has old names, and
   refuse a correct one. Self-removal depends on it.
2. **F2 and F3.** They make the README's CI promise true, and they change the same part of `press verify`.
3. **F4, parts 3 and 4.**
4. **F5, F6, F7, and F8,** then the low-severity findings.

Until F2 and F4 are fixed, each template's CI should also press a copy with differently shaped answers, build it, and run its tests.
