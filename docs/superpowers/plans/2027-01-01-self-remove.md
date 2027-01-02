# Self-removal Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `press rebrand` removes `press` from the new project by default, and refuses when the project would still call it.

**Architecture:** A new core module, `self_remove.rs`, holds the marker cutting, the search for leftover calls, the preflight, and the last deletions. `rules.rs` parses `[self_remove]`. Listed files become ordinary `[[remove]]` rules, so the existing removal plan and its checks handle them. The `rebrand` and `verify` commands call the new module.

**Tech Stack:** Rust workspace (`crates/core`, `crates/cli`), `clap`, `toml`, `cargo-nextest`, `insta` snapshots.

**Status:** revised after three reviews and approved by the owner on 2027-01-01, to be built with a separate agent for each task. Do not start before `press` 7.1.0 is released.

**Spec:** `docs/superpowers/specs/2027-01-01-self-remove-design.md`. Read it before any task. It wins over this plan.

## Global Constraints

- Work only in `~/c/template-press-rs-self-remove`, branch `feat/self-remove`. Nothing is pushed until the owner asks.
- `enabled` defaults to `true`. A missing table or a missing rules file means the defaults.
- Markers are exactly `press:template-only start` and `press:template-only end`, alone on a line in a `#`, `//`, or `<!-- -->` comment.
- Only `press/press-rules.toml` and stubs under `press/stubs/` are deleted without being listed.
- Always keep `press/press-source.toml` and `press/press-receipt.toml`.
- Exit codes: `0` success, `1` a check or step failed, `2` something must be fixed first.
- Any refusal happens before the first write and says `nothing written`.
- New core items are behind the `config` feature, like `remove.rs`. Re-export them from `crates/core/src/lib.rs` and from `src/lib.rs`. The command line crate imports from the second one.
- Every public item and field has a doc comment. Every public struct derives `Debug`, `Clone`, `PartialEq`, and `Eq`. Clippy rejects the commit otherwise.
- Coverage is about 95.1% and the floor is 95%. Run `just coverage` at the end of Tasks 4, 6, and 7. Error paths need tests too.
- Commit footers wrap at 72 characters.
- Tests must run on Windows. Use `shell_cmd_toml` from `press_cli.rs` for commands, never a bare `sh -c`.
- Commit subjects are Conventional Commits of at most 50 characters. End each message with the `Claude-Session` line from `git log -1`.
- Run tests with `cargo nextest run --locked`. Before the first build, run `just seed-target ~/c/template-press-rs`.

## Review Focus

1. A mention in a file that cannot hold comments, such as `cspell.json`: the refusal names the file and line, and `--keep-press` still works. (Task 6)
2. A marked file with CRLF endings, or with no newline at the end: the remaining bytes do not change. (Task 2)
3. A marked script that is executable stays executable. (Task 4)
4. An untracked file that calls `press`, under `--allow-dirty`: it is reported like a tracked one. (Task 3)
5. A listed file inside a folder that is renamed, such as `src/demo_widget/hook.py`: it is deleted at its new path. (Task 6)

6. A new name that turns an ordinary comment into a marker, such as `dw` renamed to `press`: refused before writing. (Task 4)

## File Structure

| File | Responsibility |
| --- | --- |
| `crates/core/src/rebrand/self_remove.rs` (new) | Markers, leftover search, preflight, cutting, last deletions |
| `crates/core/src/rebrand/rules.rs` | Parse and validate `[self_remove]` |
| `crates/core/src/rebrand/receipt.rs` | Record the removal and read it back |
| `crates/cli/src/args.rs`, `app.rs` | The two flags |
| `crates/cli/src/rebrand_cmd.rs` | Order of work and refusals |
| `crates/cli/src/rehearsal.rs` | Cut blocks in the trial press that runs before any write |
| `crates/cli/src/verify_cmd.rs` | Check after removal, leftover report, message after self-removal |
| `crates/cli/tests/self_remove.rs` (new) | End-to-end tests. Copy `RunOut` and the helpers `run_press` to `commit_all` from `acceptance.rs` |
| `Justfile` | Add `--test self_remove` to `code_test_targets`, or CI skips the new tests |

---

### Task 0: Start from 7.1.0

- [x] **Step 1:** Merge `origin/main` into `feat/self-remove` once 7.1.0 is released.
- [x] **Step 2:** Compare this plan with 7.1.0. No approved behavior changes. What the tasks now build on:
  - `check_rules` in `rule_checks.rs` checks every rule for both commands. `RuleCheckMode::Press` requires committed files and `Verify` does not. It covers listed files once they are `[[remove]]` rules.
  - `Rehearsal` in `rehearsal.rs` tries the real names in a private copy before any write. It must cut blocks too, or a name found only in a block would fail after writing.
  - `press verify` tries several shapes of names with `dry_run_problem`, which calls `run_rebrand` in `Verify` mode. Those trials include self-removal, and must accept uncommitted edits.
  - `press verify` already collects `rule_problems`, exits `2` for them, and prints one JSON document.
  - This repository's CI also presses clones of the blueprints, with `scripts/press-templates.sh`.
- [x] **Step 3:** Run `just check` and `just coverage`. Both pass: 273 tests, 95.13% of lines, 95.36% of functions, 93.44% of regions.

### Task 1: Parse `[self_remove]`

**Files:** Modify `crates/core/src/rebrand/rules.rs`, `crates/core/src/lib.rs`. Test in the `rules.rs` test module.

**Interfaces — Produces:**

```rust
pub const SELF_REMOVE_REASON: &str = "press removed itself";

pub struct SelfRemove {
    pub enabled: bool,       // default true
    pub declared: bool,      // the table is present
    pub rules_file: bool,    // press/press-rules.toml exists
    pub files: Vec<String>,  // listed files, except stub sources
    pub blocks: Vec<String>,
    pub stubs: Vec<String>,  // stub sources to delete last
}
// Write Default by hand, because enabled starts as true.
// New field on Rules: pub self_remove: SelfRemove
impl Rules { pub fn with_self_removal(&self) -> Rules }
```

`stubs` is every `stub_file` under `press/stubs/`, for all platforms, plus any listed file that is a `stub_file` elsewhere. Those must survive until the final check, so they never become `[[remove]]` rules. Collect them in `parse_rules_file`, before `select_rules` drops other platforms.

`with_self_removal` returns a copy whose `remove` also has one `RemoveRule` per entry in `files`, with `SELF_REMOVE_REASON`.

- [ ] **Step 1: Write the failing tests**

| Test | Input | Assertion |
| --- | --- | --- |
| `self_remove_defaults_without_rules_file` | no rules file | `enabled`, not `declared`, not `rules_file`, lists empty |
| `self_remove_defaults_without_table` | rules file, no table | `enabled`, not `declared`, `rules_file` |
| `self_remove_opt_out` | `enabled = false` | not `enabled`, `declared` |
| `self_remove_collects_stubs_for_all_platforms` | a `windows`-only reset with `press/stubs/w.md`, and one with `press/license.txt` | `stubs == ["press/stubs/w.md"]` on every host |
| `self_remove_listed_shared_stub_is_deleted_last` | the same, with `files = ["press/license.txt"]` | it is in `stubs`, not in `files` |
| `with_self_removal_adds_remove_rules` | `files = ["a.yml"]` | `remove` has `a.yml` with the reason. The original `Rules` is unchanged |

Add `self_remove_rejects_bad_declarations`, one case per line, each asserting the offending path or key is in the error:

- an unknown key, a non-boolean `enabled`, an absolute path, `../x`, and a duplicate in either list;
- each `ROOT_CONTROL` path in `files` and in `blocks`;
- `.gitignore`, `.gitattributes`, `.gitmodules`, and `sub/.gitignore` in `files` and in `blocks`;
- a `files` path that is also a `[[remove]]` file, inside a `[[remove]]` dir, or a `[[reset]]`, `[[regenerate]]`, `[[edit]]`, or `blocks` target;
- a `blocks` path that is also a `[[remove]]`, `[[reset]]`, or `[[regenerate]]` target. An `[[edit]]` target is accepted;
- a `files` path that is the manifest of a declared language, such as `Cargo.toml`.

- [ ] **Step 2: Run `cargo nextest run --locked -p template-press-core self_remove`.** Expected: a compile error, because `SelfRemove` does not exist.
- [ ] **Step 3: Implement.** Add `"self_remove"` to `ROOT_KEYS`, and `SELF_REMOVE_KEYS = ["enabled", "files", "blocks"]`. Reuse `declared_rel_path_str`, `reject_reserved`, `control_alias_key`, and `path_at_or_below`. Put the overlap checks in `validate_self_remove`, whose errors name `[self_remove] files` or `[self_remove] blocks`.
- [ ] **Step 4: Run the same command.** Expected: PASS. Then run `cargo nextest run --locked -p template-press-core`. Expected: PASS.
- [ ] **Step 5: Commit** `feat: parse the self_remove rules table`

### Task 2: Cut marked blocks from text

**Files:** Create `crates/core/src/rebrand/self_remove.rs`. Modify `mod.rs` and `lib.rs`. Tests inside the new file.

**Interfaces — Produces:**

```rust
pub struct CutText { pub text: String, pub blocks: usize }
/// Errors name the 1-based line of the bad marker.
pub fn cut_blocks(text: &str) -> Result<CutText, ValidationError>;
```

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn cut_blocks_removes_markers_and_content() {
    let text = "a\n  # press:template-only start\n  x\n  # press:template-only end\nb\n";
    let cut = cut_blocks(text).expect("cut");
    assert_eq!((cut.text.as_str(), cut.blocks), ("a\nb\n", 1));
}

#[test]
fn cut_blocks_keeps_remaining_bytes() {
    let crlf = "a\r\n// press:template-only start\r\nx\r\n// press:template-only end\r\nb";
    assert_eq!(cut_blocks(crlf).expect("crlf").text, "a\r\nb");
    let prose = "Write `press:template-only start` above it. # press:template-only end\n";
    let cut = cut_blocks(prose).expect("prose");
    assert_eq!((cut.text.as_str(), cut.blocks), (prose, 0));
}
```

Also test `<!-- press:template-only start -->`, two blocks in one file, and a file that is only a block (result `""`). Test that a nested start, an unclosed start, and an unopened end each fail and name their line.

- [ ] **Step 2: Run `cargo nextest run --locked -p template-press-core cut_blocks`.** Expected: FAIL to compile.
- [ ] **Step 3: Implement** with `split_inclusive('\n')`, trimming only to recognize a marker.
- [ ] **Step 4: Run it again.** Expected: PASS.
- [ ] **Step 5: Add `src/rebrand/self_remove.rs`** to `ci/expected-packed-files/template-press-core.txt`. Run `cargo nextest run --locked -p template-press --test release_contract`. Expected: PASS. Without this, the release is blocked.
- [ ] **Step 6: Commit** `feat: cut template-only blocks from text`

### Task 3: Search for leftover calls

**Files:** Modify `self_remove.rs` and `lib.rs`.

**Interfaces — Consumes:** `Rules::self_remove`, `cut_blocks`, `RemovalPlan::members()`, `SurfaceSnapshot`. **Produces:**

```rust
pub enum LeftoverKind { Blocking, Warning, MayRemain }
pub struct LeftoverCall { pub path: String, pub line: usize, pub text: String, pub kind: LeftoverKind }
/// Search the tree as it will be. `resets` holds (file, stub text). Paths are source paths.
pub fn find_planned_leftovers(target: &Path, rules: &Rules, plan: &RemovalPlan,
    resets: &[(String, String)], snapshot: &SurfaceSnapshot) -> Result<Vec<LeftoverCall>, SubstitutionError>;
/// Search files that commands wrote. `paths` are paths on disk now.
pub fn find_written_leftovers(target: &Path, rules: &Rules,
    renamed: &BTreeMap<String, String>, paths: &[String]) -> Result<Vec<LeftoverCall>, SubstitutionError>;
pub fn render_leftovers(calls: &[LeftoverCall]) -> String; // "  path:line: trimmed text"
pub fn render_leftover_counts(calls: &[LeftoverCall]) -> String; // "  path: N lines"
```

A line is `Blocking` when it contains one of these:

- `press verify`, `press clean`, or `press check-tools`. These stop working when `press` or its rules are gone. Any spaces may separate the words;
- `press-verify`, `press-rules.toml`, or `press/stubs`;
- a path in `self_remove.files` or `self_remove.stubs`. `find_written_leftovers` also tries the renamed path;
- `template-press` outside a comment, in a dependency file: `pyproject.toml`, `package.json`, `Cargo.toml`, `mise.toml`, `.flox/env/manifest.toml`, a `requirements*` file ending in `.txt` or `.in`, or a name in `REGENERATE_EXEMPTIBLE`. In these files a line that starts with `#` is a comment.

The character before `press` must not be a letter, a digit, `_`, or `-`. So `compress verify` and `wordpress-verify` are not calls.

`press rebrand` is a `Warning` everywhere. It is a setup instruction, and the guard scripts in the blueprints print it only when there is no receipt. Any match in `.md`, `.markdown`, or `.mdx` is also a `Warning`.

An argument list such as `"press", "verify"` is not found. The documentation says so.

`find_planned_leftovers` reads every regular UTF-8 file in the snapshot, tracked or not, after cutting `blocks`. It uses stub text for reset files. It skips removal plan members, `self_remove.stubs`, and the source config, rules file, and receipt. It skips symlinks and `[[regenerate]]` targets. It reads `press/press-answers.toml`, because that file stays. A match in an `[[edit]]` target is `MayRemain`, because the edit may remove it. Line numbers refer to the original file, or to the stub for a reset file.

- [ ] **Step 1: Write the failing tests**, each on a small Git fixture:
  - `leftovers_found_in_each_kind_of_file`: a hook, `Justfile`, workflow, test, `pyproject.toml`, and a JSON file are `Blocking`, with exact paths and lines. `README.md` is a `Warning`.
  - `leftovers_cover_each_command`: `press verify`, `press clean`, and `press check-tools` in a `Makefile` are `Blocking`. `press rebrand` is a `Warning`.
  - `leftovers_ignore_dependency_comments`: `# lint config in template-press` in `pyproject.toml` gives no result. The dependency line does.
  - `leftovers_ignore_what_will_be_gone`: listed files, marked blocks, `[[remove]]` files, stubs, and control files give no result.
  - `leftovers_read_reset_output`: a clean target with a stub that says `press verify` is reported. A target that says it with a clean stub is not.
  - `leftovers_mark_edit_targets_as_may_remain`, and `leftovers_skip_regenerate_targets`. Then `written_leftovers_find_them`, for an edited file and `uv.lock`.
  - `leftovers_include_untracked_files`.
  - `leftovers_allow_lookalikes`: a link to `https://github.com/smorinlabs/template-press`, `./bin/compress verify out.zip`, and `npx wordpress-verify` in a shell script give no result.
  - `leftover_lines_match_the_original_file`: a call below a cut block reports its original line.
- [ ] **Step 2: Run `cargo nextest run --locked -p template-press-core leftover`.** Expected: FAIL to compile.
- [ ] **Step 3: Implement.** Both functions share one private line matcher.
- [ ] **Step 4: Run it again.** Expected: PASS.
- [ ] **Step 5: Commit** `feat: find calls to a removed press`

### Task 4: Preflight, cutting, and last deletions

**Files:** Modify `self_remove.rs` and `lib.rs`.

**Interfaces — Consumes:** Tasks 1 and 2, `is_clean_tracked_file`, `rewrite_file`, `safe_write_with_sync`, `translate_path`. **Produces:**

```rust
/// Problems with blocks, the rules file, and stubs. Listed files are covered by
/// `check_remove_targets`, which this task makes `pub` and exports for Task 7.
pub fn preflight_self_removal(target: &Path, rules: &Rules, table: &SubstitutionTable,
    already_removed: bool, require_clean: bool) -> Result<Vec<String>, SubstitutionError>;
/// Cut every block at its current path. Returns the paths that changed.
pub fn apply_block_cuts(target: &Path, rules: &Rules, renamed: &BTreeMap<String, String>,
    fsync: FsyncPolicy) -> Result<Vec<String>, SubstitutionError>;
pub struct ControlRemoval { pub deleted: Vec<String>, pub failed: Vec<(String, String)> }
/// Delete the rules file, then stubs, then an empty press/stubs. Continues after a failure.
pub fn delete_press_files(target: &Path, rules: &Rules,
    renamed: &BTreeMap<String, String>) -> Result<ControlRemoval, SubstitutionError>;
```

`preflight_self_removal` reports each block, the rules file, or stub that is missing, untracked, modified, or not a regular file. It reports marker errors. It reports a block file without markers unless `already_removed`.
With `require_clean = false`, it skips the untracked and modified checks. It also rewrites each block file in memory, with the rows and `keep_names` the engine would use for it. It reports the file if the list of marker lines differs before and after. That catches a marker that would change, and a comment that would become one. It reports a listed file, block file, or stub that is one of the snapshot's visibility inputs, such as a tracked `core.excludesFile`.

- [ ] **Step 1: Write the failing tests:**
  - `preflight_reports_dirty_and_untracked_press_files`: a modified rules file, an untracked stub, and a modified block file give three problems, each naming its file.
  - `preflight_without_require_clean_allows_local_edits`: the same three files give no problem.
  - `preflight_reports_missing_markers_unless_already_removed`.
  - `preflight_reports_names_that_rewrite_markers`: with `app_name = "press"`, the problem names the file and the marker. With `app_name = "acmectl"`, there is none.
  - `preflight_reports_names_that_create_markers`: a block file also has `# dw:template-only start` and `end`. Renaming `dw` to `press` is reported.
  - `preflight_reports_visibility_inputs`: a listed file that is the repository's `core.excludesFile` is reported.
  - `apply_block_cuts_follows_renames_and_keeps_mode`: a block file under `src/demo_widget/` is cut at its new path and, on Unix, mode `0o755` is unchanged.
  - `delete_press_files_keeps_source_and_receipt`: the rules file, stubs, and empty `press/stubs` are gone. An unlisted file in `press/stubs` keeps the folder.
  - `delete_press_files_continues_after_failure` (Unix): with `press/stubs` at mode `0o555`, the rules file is deleted and the stub is in `failed`. Restore the mode at the end.
- [ ] **Step 2: Run `cargo nextest run --locked -p template-press-core self_remove`.** Expected: FAIL to compile.
- [ ] **Step 3: Implement.** Check every path with `assert_under_root` and `assert_ancestors_real`, as `apply_removals` does.
- [ ] **Step 4: Run it again.** Expected: PASS.
- [ ] **Step 5: Commit** `feat: check and apply press self-removal`

### Task 5: Record the removal in the receipt

**Files:** Modify `crates/core/src/rebrand/receipt.rs`, `lib.rs`, and every `ReceiptData` literal, in `rebrand_cmd.rs`, `rehearsal.rs`, and tests.

**Interfaces — Produces:**

```rust
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SelfRemoveRecord { pub removed: bool, pub press_files: Vec<String>, pub blocks: Vec<String> }
// New field on ReceiptData: pub self_remove: Option<&'a SelfRemoveRecord>
pub fn self_remove_from_receipt(text: Option<&str>) -> SelfRemoveRecord; // tolerant, like its neighbors
/// Some(message) when the receipt says removed and press/press-rules.toml is missing.
pub fn self_removed_problem(target: &Path) -> Result<Option<String>, SubstitutionError>;
```

The receipt gains `self_removed = true` when `removed`, and a `[press.self_remove]` table with `press_files` and `blocks`. Write `self_removed` with the other `[press]` keys, before any child table. Listed files stay in the existing `[[press.remove]]` rows. Without a record, the output is byte-for-byte as before.

Message text:

```text
press removed itself from this project (press/press-receipt.toml), so it has no template rules.
To make another project, start from a fresh copy of the template.
To use press here anyway, restore press/press-rules.toml and its stubs. Find the commit that deleted them with:
  git log --diff-filter=D -1 -- press/press-rules.toml
```

When `removed`, the header comment says: `To press again, restore press/press-rules.toml and its stubs from Git.` It replaces `Delete it (or use --force) to press again.`

- [ ] **Step 1: Write the failing tests:** a write and read round trip; unchanged output without a record (compare with the time stamp line removed); the header in both cases; and `self_removed_problem` with a receipt and rules, a receipt without rules, a receipt without `self_removed`, and no receipt. Only the second gives a message. Malformed TOML gives a default record.
- [ ] **Step 2: Run `cargo nextest run --locked -p template-press-core receipt`.** Expected: FAIL to compile.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: Run it again, then `cargo check --locked --workspace --all-targets`.** Expected: both pass.
- [ ] **Step 5: Commit** `feat: record self-removal in the receipt`

### Task 6: Remove `press` during `press rebrand`

**Files:** Modify `args.rs`, `app.rs`, `rebrand_cmd.rs`, `rehearsal.rs`, `clean_cmd.rs`, `Justfile`, `.config/nextest.toml`, existing tests, and the `rebrand` help snapshot. Create `crates/cli/tests/self_remove.rs`.

**Interfaces — Consumes:** everything above. **Produces:** `RebrandOptions { keep_press: bool, remove_press: bool, .. }`.

Order inside the command:

1. `self_removed_problem` is the first check after the Git repository check. It applies with and without `--force`. Exit `2`. `press clean` makes the same check first.
2. `active = opts.remove_press || (rules.self_remove.enabled && !opts.keep_press)`. When active, use `rules.with_self_removal()` from the first use of `rules`.
3. Read the earlier `SelfRemoveRecord` with `prior_removed`, before `--force` invalidates the receipt. Pass it to `preflight_receipt`, `run_press_apply`, and the private final check. A block file recorded there may be missing at its listed path if it is at its renamed path.
   Add `preflight_self_removal` to `gate_problems`. `require_clean` is true only for `RuleCheckMode::Press`, because `press verify` tries names through this same code. Run it and step 4 before `preflight_rename_noreplace`, which creates temporary files. `already_removed` is true only if `self_remove_from_receipt(..).removed` and `receipt_binding_problem(..)` is `None`.
4. Run `find_planned_leftovers`. If any result is `Blocking`, print `error: the new project would still call press, which removes itself — nothing written:`, the rendered blocking calls, and a hint that names `[self_remove]`, `enabled = false`, and `--keep-press`. Exit `2`. Print the others as a warning, with one line per file, and continue. `--verbose` prints every line. Say `may remain after [[edit]]` for that kind.
5. Show the cuts and the rules file and stubs in the plan, with the listed files. `--dry-run` prints the whole plan first, then the blocking calls, and exits `2` for them.
6. In `run_press_apply`, call `apply_block_cuts` directly after `apply_removal_plan`. In `Rehearsal::problem_in_copy`, call it directly after the planned files are deleted, before `restage_sandbox`. `Rehearsal` gets the same rules as the real press, so listed files are already gone there.
7. After `pressed_tree_fails_verify` passes, and directly before writing the source config, fail without a receipt if a removed path exists again, or if `find_written_leftovers` returns a blocking call for the written edit and regenerate outputs. This runs even when the template has no commands. Translate each recorded output to its renamed path. For a `dir` output, pass every file below it, ignored files included.
8. Write the source config, then the receipt, then call `delete_press_files`. If anything is in `failed`, print `error: the rebrand is complete, but these press files could not be deleted:` with the list and `Delete them by hand.` Do not print the restore hint. Exit `1`.
9. On success, print `press removed itself from this project`. Then name any other file still in `press/`. If a remaining Markdown file mentions `press-verify`, print: `Do not make press-verify a required check: this project has no such check, so GitHub would wait for it forever.` and name the files.

The record has `removed = prior.removed || (active && rules.self_remove.rules_file)`. Its lists are this run's entries plus the earlier ones, without duplicates.

- [ ] **Step 1: Write the failing tests** in `self_remove.rs`. The fixture is a Python template, `demo_widget` to `acme_tool`, with a workflow, `lefthook.yml` and `Justfile` blocks, a stub, and a `uv.lock` copied from `pyproject.toml` by a `[[regenerate]]` command. `app_name` must appear in a file, or the final check fails. Fixtures without a rules file must not contain `uv.lock`. Before a second press, commit the first result, point `origin` at the new repository, and use different answers.

| Test | Assertion |
| --- | --- |
| `removes_press_by_default` | Exit `0`. Workflow, rules file, and stubs gone. Blocks cut. `uv.lock` has no `template-press`. Source config and receipt present, with `self_removed = true` |
| `flags_without_rules_file`, `flags_without_table`, `flags_when_enabled`, `flags_when_disabled` | Each with no flag, `--keep-press`, and `--remove-press`: removed or kept as the spec says |
| `no_rules_file_is_not_locked` | No `self_removed` in the receipt, and `--force` can press again |
| `flags_conflict` | Both flags: exit `2`. Run the built program, because `run_press` panics on argument errors |
| `clean_after_removal_explains` | `press clean` exits `2` with the message from Task 5 |
| `reminds_about_required_check` | With `press-verify` in a retained Markdown file, stdout has the reminder and the file name |
| `names_other_press_files` | An unlisted `press/press-answers.example.toml` stays and is named |
| `second_press_keeps_history` | After restoring and pressing again with `--force --keep-press`, the receipt still lists the first run's files and blocks |
| `leftover_call_writes_nothing` | For a hook, recipe, workflow, test, dependency, `cspell.json`, and reset output: exit `2`, names `path:line`, and `git status --porcelain` is empty. With `--keep-press`, exit `0` |
| `markdown_mention_only_warns` | Exit `0`, and stderr names the line |
| `leftover_in_regenerated_or_edited_file_fails` | Exit `1`, no receipt |
| `command_that_restores_a_removed_file_fails` | Exit `1`, no receipt |
| `bad_markers_write_nothing` | Exit `2`, tree clean |
| `uncommitted_rules_write_nothing` | With `--allow-dirty`: exit `2`, and the edit is still there |
| `marker_name_collision_writes_nothing` | `app_name = "press"`: exit `2`, tree clean |
| `listed_file_in_renamed_folder_is_deleted` | Neither `src/demo_widget/hook.py` nor `src/acme_tool/hook.py` exists |
| `second_press_is_refused_until_restored` | With and without `--force`: exit `2`. After `git checkout <commit> -- press/press-rules.toml press/stubs` and a commit, `--force` exits `0` |
| `interrupted_after_receipt_is_safe` | Put the rules file back, as if the run stopped before deleting it: a run without `--force` reports the existing receipt. Delete only the rules file and keep stubs: refused |
| `failed_last_delete_reports_completion` (Unix) | Exit `1`, receipt present, message names the stub, and no `git clean` in stderr |
| `keep_press_then_stale_path_is_named` | After `--keep-press` renames a listed file, `press verify` passes. A second press with `--force` exits `2`, names the old path, and writes nothing |
| `name_only_in_a_block_writes_nothing` | A `display_name` found only inside a block: exit `1`, `nothing written`, tree clean |
| `dry_run_lists_everything` | Output lists the file, block, rules file, and stub. Tree clean |

- [ ] **Step 2: Add `--test self_remove` to `code_test_targets`, and change the Windows timeout filter to `binary(/^(acceptance|self_remove)$/)`. Run `cargo nextest run --locked -p template-press-cli --test self_remove`.** Expected: FAIL, because the flags do not exist.
- [ ] **Step 3: Implement the order above.** Use `conflicts_with` for the flags. Help text: `Keep press in the new project.` and `Remove press from the new project, even if the template keeps it.`
- [ ] **Step 4: Run it again.** Expected: PASS. Then set `enabled = false` in this repository's `press/press-rules.toml`. Its own name is `press`, so its text is full of matches, and its tests press it.
- [ ] **Step 5: Run `cargo nextest run --locked --workspace`.** Existing tests that use `press` after pressing need `--keep-press`: `acceptance_r1b_…`, `acceptance_r2_cargo_workspace…`, `acceptance_r3_self_press…`, `rebrand_end_to_end…`, and some in `verify_matches_rebrand.rs`. Add it only where a test runs `press` in the new project or reads its rules. List each one in the report, and do not weaken an assertion. Any other failure is a bug in this work. Update the help snapshot with `INSTA_UPDATE=always`, then read its diff. Expected: PASS.
- [ ] **Step 6: Commit** `feat!: remove press from new projects`, with a `BREAKING CHANGE:` footer that names the default, `enabled = false`, and `--keep-press`.

### Task 7: Rehearse the removal in `press verify`

**Files:** Modify `crates/cli/src/verify_cmd.rs`. Test in `self_remove.rs`.

**Interfaces — Consumes:** Tasks 1 to 5. **Produces:** optional `leftover_calls`, an array of `{path, line, text, kind}`, and `after_removal`, a string, in the `--json` output.

Behavior:

1. `self_removed_problem` comes first. Exit `2`.
2. With a receipt, or with `enabled = false`, behave as today.
3. Otherwise add the problems from `preflight_self_removal` (`require_clean = false`) and from `check_remove_targets` for the listed files (`committed = false`) to `rule_problems`. They then exit `2` with the existing text and JSON. Plan removals from `rules.with_self_removal()` and run `find_planned_leftovers`.
4. If `files` or `blocks` is not empty and nothing has failed yet, check the tree after removal. Copy the target to a second sandbox, add the origin remote as `prepare_pressed_copy` does, apply only the block cuts and the deletion of listed files, and run the same check there with self-removal and the name shapes off. Capture its output. Keep the rules, the stubs, and the files that `[[remove]]` will delete, because the check needs them. This doubles the run time only for templates that list something.
5. Do both before the name shapes and before anything is printed, and make them part of `failed`. So there is still one report and one JSON document, and the name shapes run only once, after both checks pass.
6. `Blocking` calls exit `1`, with or without the table, because `press rebrand` would refuse. End with: `press rebrand will refuse this template until [self_remove] is complete, or enabled = false is set.` `Warning` and `MayRemain` results never fail the check. A problem that only the check after removal finds exits `1`, including a missing `display_name`. Print its text after the line `after removing press:`, and put it in the JSON field `after_removal`.

- [ ] **Step 1: Write the failing tests:**
  - `verify_passes_complete_template` and `verify_passes_opted_out_template`.
  - `verify_fails_on_leftover_with_table`: exit `1`, names `path:line`. With `--json`, `verified` is false and `leftover_calls` has it.
  - `verify_fails_on_leftover_without_table`: exit `1`, with the same line and the sentence about `press rebrand`.
  - `verify_and_rebrand_agree`: for a complete template, a leftover call, bad markers, a missing listed file, and `enabled = false`, `press verify` exits `0` exactly when `press rebrand` does.
  - `verify_catches_a_name_only_in_a_block`: a `display_name` found only inside a block passes uncut and fails the rehearsal with exit `1`.
  - `verify_prints_one_json_document`: with a passing first check and a failing rehearsal, stdout parses as one document, and `verified` is false.
  - `verify_reports_bad_markers`: exit `2`.
  - `verify_accepts_uncommitted_template_changes`: with a modified rules file, block file, and stub, exit `0` and no warning about name shapes.
  - `verify_in_self_removed_project_explains`: exit `2`, and after restoring the files it exits `0`.
  - `verify_ignore_in_a_block_needs_force`: a `[[verify.ignore]]` entry for cut text fails the rehearsal, and passes with `force = true`.
  - `verify_does_not_change_the_target`: `git status --porcelain` is empty afterward.
- [ ] **Step 2: Run `cargo nextest run --locked -p template-press-cli --test self_remove verify`.** Expected: FAIL.
- [ ] **Step 3: Implement.** Give the private `verify` function a parameter that turns self-removal and the name shapes off, and call it on the second sandbox with its own output buffers.
- [ ] **Step 4: Run it again, then `cargo nextest run --locked --workspace`.** Expected: PASS.
- [ ] **Step 5: Keep this repository's CI working.** `.github/workflows/press-verify.yml` runs the new `press` on pinned blueprint commits that have no table. It also presses clones of them with `scripts/press-templates.sh`, and then runs `press verify` in each new project. Before either step, append `[self_remove]` with `enabled = false` to the rules of each checked-out copy and commit it there, because a clone contains only commits. Remove that step for a blueprint when its pin moves to a commit with the table. Run the workflow's commands locally. Expected: exit `0` for each blueprint.
- [ ] **Step 6: Commit** `feat: rehearse self-removal in press verify`

### Task 8: Documentation and real templates

**Files:** Modify `docs/reference/rules-reference.md`, `docs/reference/cli-reference.md`, `docs/reference/project-structure.md`, `README.md`, `EXAMPLECLI.md`, `projects/P03-self-removal.md`, and `PROJECTS.md`.

- [ ] **Step 1: Document** the table, markers, flags, leftover rule with its limits, the receipt fields, and the behavior afterward. Say that JSON and prose must be reworded, and that an `[[edit]]` rule also runs with `--keep-press`. In the README CI section, say that the workflow belongs in `[self_remove] files`. Say that a cut can leave code that a formatter would change, so format after pressing. Say that a passing `press verify` does not prove that the project builds. Add a short "Moving to 8.0.0" section for template authors. It says that updating the version alone makes `press verify` fail until the table is complete, and that a template whose `app_name` is `press` cannot use `blocks`.
- [ ] **Step 2: Try the four blueprints.** Clone `smorinlabs/py-launch-blueprint`, `rs-launch-blueprint`, `ts-launch-blueprint`, and `mcp-launch-blueprint` into the scratch directory. Never use the checkouts in `~/c`. For each, run the new binary:
  - without a table, `press verify` exits `1` and `press rebrand` exits `2` for the first three, and nothing is written;
  - for the MCP template, record both results: its new CI may add calls to `press`;
  - `press rebrand --keep-press` exits `0` for all four.

  Then add a complete `[self_remove]` table and markers to a fresh clone of each. Run the template's own tests on the marked template. Press it, format the new project, and run its tests, type checks, lint, lockfile check, and build. Compare with a project made with `--keep-press`. Only the `press` tests may be missing. Record the results, and any edits the blueprint needs, in the project file. Push nothing.
- [ ] **Step 3: Run the full gate.** `just check`, `just ci-local`, `just coverage`, and `just msrv-check`. Expected: all pass. On macOS, `just ci-local` skips the last two, so run them separately. CI covers Windows and Linux.
- [ ] **Step 4: Update** `projects/P03-self-removal.md` and `PROJECTS.md`.
- [ ] **Step 5: Commit** `docs: explain press self-removal`

## After the last task

Review the whole branch, then ask the owner before pushing or opening a pull request. The release itself and the blueprint pull requests are separate work.
