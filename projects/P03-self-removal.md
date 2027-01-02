# [~] Project P03: Remove press from new projects (v8.0.0)

**References**

- **Trunk:** [PROJECTS.md](../PROJECTS.md)
- **Design:** [Self-removal design](../docs/superpowers/specs/2027-01-01-self-remove-design.md)
- **Plan:** [Self-removal plan](../docs/superpowers/plans/2027-01-01-self-remove.md)

**Goal/Requirement**: `press rebrand` removes `press` from the new project by default. A template whose output is
itself a template turns this off.

**Out of Scope**

- Projects that were already pressed
- Changes to the launch blueprints, which adopt the setting after the release

### Tests & Tasks

Each task writes its tests first.

- [x] [P03-T01] Parse the `[self_remove]` table
- [x] [P03-T02] Cut marked blocks from text
- [x] [P03-T03] Search for leftover calls to `press`
- [x] [P03-T04] Check and apply the removal
- [x] [P03-T05] Record the removal in the receipt
- [x] [P03-T06] Remove `press` during `press rebrand`
- [x] [P03-T07] Rehearse the removal in `press verify`
- [x] [P03-T08] Update the documentation and try the four launch blueprints

### Automated Verification

- `just check` passes
- `just ci-local` passes

### Manual Verification

- A project made from a copy of `py-launch-blueprint` has no `press verify` wiring, and its `just check` passes

### Trials on the launch blueprints

The trials used fresh clones on 2027-01-01. Nothing was pushed.

| Blueprint              | Commit tried |
| ---------------------- | ------------ |
| `py-launch-blueprint`  | `0552a955`   |
| `rs-launch-blueprint`  | `9cb4eb83`   |
| `ts-launch-blueprint`  | `2eadfe04`   |
| `mcp-launch-blueprint` | `b710961c`   |

The same results held for all four:

| Template  | Command                         | Result                                               |
| --------- | ------------------------------- | ---------------------------------------------------- |
| Untouched | `press verify`                  | Exit code `1`, because a new project would call `press` |
| Untouched | `press rebrand`                 | Exit code `2`, and no file changed                   |
| Untouched | `press rebrand --keep-press`    | Exit code `0`                                        |
| Marked    | `press verify`                  | Exit code `0`                                        |
| Marked    | `press rebrand`                 | Exit code `0`                                        |
| Marked    | `press rebrand --keep-press`    | Exit code `0`                                        |

"Marked" means that the template has a complete `[self_remove]` table, markers, and the edits below. Compared with a
`--keep-press` project, a new project lost only files that belong to `press`.

### What each blueprint needs

| Blueprint              | `files` | `blocks` | Other edits                                                                                     |
| ---------------------- | ------- | -------- | ----------------------------------------------------------------------------------------------- |
| `py-launch-blueprint`  | 2       | 11       | Reword comments and docs. Change the acceptance test.                                           |
| `rs-launch-blueprint`  | 4       | 10       | Move the `press verify` tests to `tests/contracts/press_verify.rs`. Reword comments, docs, and two stubs. Change the acceptance test. |
| `ts-launch-blueprint`  | 3       | 10       | Move the rule tests to `tests/press-rules.test.ts`. Reword `.claude/settings.json`, comments, and docs. Change the acceptance test. |
| `mcp-launch-blueprint` | 1       | 4        | Call `press-verify` on its own line in the `all` recipe. Reword one comment. Change the acceptance test. |

"Change the acceptance test" means that the test that presses a copy must no longer expect `press verify` to work there.

The complete tables:

`py-launch-blueprint`:

- `files`: `.github/workflows/press-verify.yml`, `tests/meta/test_press_platform.py`
- `blocks`: `AGENTS.md`, `Justfile`, `docs/PROJECT_SETUP.md`, `docs/source/about/design_decisions.md`, `docs/source/tasks/using_ci_cd.md`, `docs/source/web/index.md`, `lefthook.yml`, `llms.txt`, `pyproject.toml`, `tests/meta/test_ci_change_detection.py`, `tests/meta/test_pre_push_hook.py`

`rs-launch-blueprint`:

- `files`: `.github/workflows/press-verify.yml`, `press/requirements.in`, `press/requirements.txt`, `tests/contracts/press_verify.rs`
- `blocks`: `.github/workflows/ci.yml`, `Justfile`, `docs/PROJECT_SETUP.md`, `docs/tasks/ci-cd-and-security.md`, `lychee.toml`, `scripts/remove_web_crate.py`, `scripts/test_remove_web_crate.py`, `tests/contracts/community_contract.rs`, `tests/contracts/docs_contract.rs`, `tests/contracts/main.rs`

`ts-launch-blueprint`:

- `files`: `.github/workflows/press-verify.yml`, `press/press-answers.example.toml`, `tests/press-rules.test.ts`
- `blocks`: `.flox/env/manifest.toml`, `AGENTS.md`, `Justfile`, `docs/PROJECT_SETUP.md`, `docs/tasks/setting-up-development.md`, `docs/tasks/using-ci-cd.md`, `lefthook.yml`, `mise.toml`, `scripts/test-changed.mjs`, `tests/repo-hygiene.test.ts`

`mcp-launch-blueprint`:

- `files`: `press/press-answers.example.toml`
- `blocks`: `.github/dependabot.yml`, `.github/workflows/ci.yml`, `Justfile`, `README.md`

### Before the release

- On 2027-01-02, all four blueprints were limited to `template-press<8`, so they keep working when 8.0.0 is published:
  `py-launch-blueprint` #658, `rs-launch-blueprint` #89, `ts-launch-blueprint` #142, and `mcp-launch-blueprint` #11. All are merged.
- Each blueprint adopts 8.0.0 in its own pull request after the release. That pull request removes the limit, adds the
  `[self_remove]` table and the edits above, and raises every version that the blueprint names.
- The commits tried are older than these changes. The prepared changes need a refresh before they become pull requests.
- **Decided:** If an `[[edit]]` target still calls `press`, `press verify` warns and passes. It runs no commands, so it cannot
  know whether the command removes the call. If the call stays, `press rebrand` fails after it has changed files. In the
  trials, one comment in `pyproject.toml` of a copy of `py-launch-blueprint` showed this. The rules reference lists it with
  the other [known cases](../docs/reference/rules-reference.md#when-press-verify-passes-and-press-rebrand-fails).
