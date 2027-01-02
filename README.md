# Template Press

[![PyPI](https://img.shields.io/pypi/v/template-press.svg)](https://pypi.org/project/template-press/)
[![npm](https://img.shields.io/npm/v/template-press.svg)](https://www.npmjs.com/package/template-press)
[![crates.io](https://img.shields.io/crates/v/template-press-cli.svg)](https://crates.io/crates/template-press-cli)
[![CI](https://github.com/smorinlabs/template-press-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/smorinlabs/template-press-rs/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)

**Turn any working repository into a template. No placeholders required.**

Template Press gives a copy of your repository a new identity. Its `press` command changes the
package, repository, and command names, along with the author, email, and GitHub owner. It renames
the matching files and folders, then checks its own work before reporting success.

Your template stays a normal project: you can build it, test it, and ship it like any other.

```bash
uvx --from "template-press>=6.1.0" press rebrand --target ./my-new-project \
  --config press-answers.toml --accept-discovery --dry-run
```

This is the second generation of Template Press. It is rewritten in Rust and
[6 to 10 times faster](#the-second-generation) than the original
on the repositories we measured.

## Why Template Press

Most template tools ask you to replace real names with placeholders such as
`{{ cookiecutter.project_slug }}`. The template then stops being a project you can run directly.
You have to generate a copy before you can find out whether it still works.

Template Press starts from the real names instead:

- **Your template keeps working.** Your editor, tests, and CI run on the template itself.
- **An existing repository is enough.** There is no conversion step. `press` reads the current names
  from `pyproject.toml`, `package.json`, `Cargo.toml`, and the Git remote.
- **Mistakes stop the run.** `press` scans the result for the old names, including other spellings such
  as `AcmeWidget` and binary files. If it finds any, it exits with an error and does not write its
  success receipt.
- **Names that cannot work are refused early.** `press` tries your names in a private copy before it
  changes your files.
- **You can test the template in CI.** `press verify` gives a private copy a made-up identity and
  reports any old names that survive.
- **Nothing is hidden.** `--dry-run` lists every planned change without touching your files.

## How it compares

|                                        | Template Press               | [Cookiecutter]                    | [Copier]                          | [GitHub template repository][gh] |
| -------------------------------------- | ---------------------------- | --------------------------------- | --------------------------------- | -------------------------------- |
| **What a template is**                 | A normal, working repository | A folder with placeholders        | A folder with placeholders        | A normal, working repository     |
| **Changes names for you**              | Yes                          | Yes, where you added placeholders | Yes, where you added placeholders | No, it copies files as they are  |
| **Scans the result for old names**     | Yes                          | No                                | No                                | No                               |
| **Asks questions interactively**       | No, it reads an answers file | Yes                               | Yes                               | No                               |
| **Optional features based on answers** | No                           | Yes                               | Yes                               | No                               |
| **Updates projects made earlier**      | No                           | No, but [Cruft] adds this         | Yes                               | No                               |
| **Project types**                      | Any; finds names in 3 types  | Any                               | Any                               | Any                              |

**Choose Template Press** when you have a real project and want to start new ones from it. It finds the
names in Python, Node, and Rust projects itself; for other types, you list them in a file.

**Choose Copier** when generated projects must keep receiving template updates. **Choose Cookiecutter**
when you want prompts, optional features, or one of its many existing templates.

Template Press also works well with GitHub template repositories: GitHub makes the copy, and `press`
gives it a new identity.

[Cookiecutter]: https://cookiecutter.readthedocs.io/
[Copier]: https://copier.readthedocs.io/en/stable/comparisons/
[Cruft]: https://cruft.github.io/cruft/
[gh]: https://docs.github.com/en/repositories/creating-and-managing-repositories/creating-a-repository-from-a-template

## The second generation

The [first generation](https://github.com/smorinlabs/template-press) was written in Python and ended
at version 5.0.0. Version 6 is a Rust rewrite under the same package name.

| Task                                  | Files | Python 5.0.0 | Rust 6.1.0 |  Speedup |
| ------------------------------------- | ----: | -----------: | ---------: | -------: |
| Test a template with `press verify`   | 9,905 |      119.3 s |     12.0 s |  **10×** |
| Preview a rebrand with `--dry-run`    |   378 |        7.0 s |      1.0 s |   **7×** |
| Test a template with `press verify`   |   378 |        7.2 s |      1.3 s | **5.7×** |
| Start the program (`press --version`) |       |        61 ms |       4 ms |  **15×** |

These are median times on an Apple M4 Pro. See
[how they were measured](https://github.com/smorinlabs/template-press-rs/blob/main/docs/benchmarks/python-vs-rust-report.md#python-500-and-rust-610).

What else changed:

- **No Python needed.** You get one native program from PyPI, npm, Cargo, or GitHub Releases.
- **Prebuilt programs.** Linux and macOS on x64 and ARM64, and Windows on x64. For Alpine and other musl
  systems, install from PyPI or npm.
- **A stricter finish.** The pressed project must pass `press verify` in a private copy before you
  get a receipt.
- **No `unsafe` Rust** in this project's own code.

## Install

Run it without installing:

```bash
uvx --from "template-press>=6.1.0" press --help
```

```bash
npx template-press --help
```

Or install the `press` command:

| Using                  | Command                                     |
| ---------------------- | ------------------------------------------- |
| **uv**                 | `uv tool install template-press`            |
| **pip**                | `pip install template-press`                |
| **npm**                | `npm install -g template-press`             |
| **Cargo, prebuilt**    | `cargo binstall template-press-cli`         |
| **Cargo, from source** | `cargo install --locked template-press-cli` |

<details>
<summary>Install with a shell script</summary>

Linux and macOS:

```bash
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/smorinlabs/template-press-rs/releases/latest/download/template-press-cli-installer.sh | sh
```

Windows PowerShell:

```powershell
powershell -ExecutionPolicy Bypass -c "irm https://github.com/smorinlabs/template-press-rs/releases/latest/download/template-press-cli-installer.ps1 | iex"
```

</details>

You also need Git. Windows on ARM64 has no prebuilt program yet.

## Quick start

**1. Copy your template.** Clone it, and leave its `origin` remote unchanged until the last step:
`press` reads the template's owner and repository name from there. The clone must have no uncommitted
changes.

If the template has a [`press/press-source.toml`](#prepare-a-template) file, you can use GitHub's
**Use this template** button instead. Without that file, don't use the button: `press` would miss links
to the original owner.

**2. Describe the new project.** Save this as `press-answers.toml`, next to the copy and not inside it:

```toml
[answers]
package_name = "orbit_tools"
repo_name = "orbit-tools"
app_name = "orbit"
author = "Jane Dev"
email = "jane@example.com"
owner = "janedev"
```

Some projects need more names. `press` stops and tells you which one is missing:

- **Node:** if `press` asks for `npm_name`, add the full new package name, such as
  `npm_name = "@janedev/orbit-tools"`. This is usual for names that start with `@`.
- **Rust:** add a `cargo_names` section. If the template has a `press/press-source.toml`, use the same
  keys as its `[identity.cargo_names]`. Otherwise, each key is a current crate or program name, written
  with underscores. For a crate `acme-widget` with a program named `acmectl`:

  ```toml
  [answers.cargo_names]
  acme_widget = "orbit-tools"
  acmectl = "orbit"
  ```

  If the program has the same name as the crate, leave out the second line and set `app_name` to
  `"orbit_tools"`.

- **Templates with a `press/press-source.toml`:** also add any other name listed there, such as
  `display_name` or `cli_name`.

**3. Preview the changes.** This writes nothing:

```bash
press rebrand --target ./orbit-tools --config press-answers.toml --accept-discovery --dry-run
```

`--accept-discovery` lets `press` use the current names it finds. You don't need it if the template
already has a `press/press-source.toml` file.

**4. Apply them.** Run the same command without `--dry-run`. Here is part of the output for a small
Python project:

```text
  [replace] README.md  —  fields=['repo_name']
  [replace] pyproject.toml  —  fields=['package_name']
  [rename ] src/acme_widget  —  → src/orbit_tools
  [rename ] tests/test_acme_widget.py  —  → tests/test_orbit_tools.py
Applied: 5 replaced, 2 renamed, 0 reset, 0 removed, 0 edited, 0 regenerated, 0 skipped.
verified: no identity leftovers. receipt: ./orbit-tools/press/press-receipt.toml
```

**5. Review and commit.** Open the new project with `cd orbit-tools`. Check `git diff`, run your
tests, then commit, including the new `press/` folder. It holds the project's current names and the receipt.

If the template has rules in `press/press-rules.toml`, `press` removes them from the new project, because most projects
are not templates. Add `--keep-press` to the
command if yours will be one. If every project made from a template is a template too, set `enabled = false` under
`[self_remove]` in its rules.

If you cloned the template, also point `origin` at the new repository, from inside that folder:

```bash
git remote set-url origin https://github.com/janedev/orbit-tools.git
```

If a run fails partway, `press` writes no receipt and may leave some files changed. Fix the cause, then
start again from a fresh copy.

## Prepare a template

A template needs one file, and can have a second.

**`press/press-source.toml`** records the template's current names. Commit it so that `press` can refuse
to run on the wrong repository:

```toml
[identity]
package_name = "acme_widget"
repo_name = "acme-widget"
app_name = "acmectl"
author = "Ann Smith"
email = "ann@acme.test"
owner = "acme-labs"
```

A Rust template also lists its crate and program names. You choose the keys, and every answers file must
use the same ones:

```toml
[identity.cargo_names]
acme_widget = "acme-widget"
acmectl = "acmectl"
```

**`press/press-rules.toml`** is optional. It handles everything that is more than a rename:

```toml
[rules]
languages = ["python"]
keep_names = ["acme-widget-action"] # a separate project, so leave its name alone

[[reset]] # start the changelog again
file = "CHANGELOG.md"
stub = "# Changelog\n"

[[remove]] # delete files that only the template needs
dir = "docs/maintainers"
reason = "Notes for template maintainers"

[[regenerate]] # rebuild the lockfile under the new name
file = "uv.lock"
command = ["uv", "lock"]

[self_remove] # delete what only works with press
files = [".github/workflows/press-verify.yml"]
```

There are also rules for custom name patterns (`[[replace]]`), small edits (`[[edit]]`), and ignored
files (`[[clean]]`). The [rules reference][rules] explains them.

> [!IMPORTANT]
> `[[regenerate]]` and `[[edit]]` rules can run commands. Read a template's rules before you press it.

[rules]: https://github.com/smorinlabs/template-press-rs/blob/main/docs/reference/rules-reference.md

### Keep it working in CI

Run `press verify` on every pull request, so a new file can't quietly break the template:

```yaml
name: Press verify
on: [pull_request]
permissions:
  contents: read
jobs:
  verify:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v7
      - uses: astral-sh/setup-uv@v10.0.0
      - run: uvx --from template-press==7.1.2 press verify # x-release-please-version
```

`press verify` also checks your rules, as `press rebrand` does. It never runs your `[[edit]]` and
`[[regenerate]]` commands, and it lists everything it could not check. To prove that a new project builds,
also press a copy in CI, then build and test it.

A new project has no use for this workflow, because `press rebrand` removes `press` from it. Save the workflow as
`.github/workflows/press-verify.yml` and list that path in `[self_remove]`, as shown above. If anything else in the
template calls `press`, such as a Git hook, `press verify` fails and shows the line. The rules reference explains
[how to remove it][self-remove], and how to turn this off for a template that makes other templates.

[self-remove]: https://github.com/smorinlabs/template-press-rs/blob/main/docs/reference/rules-reference.md#self_remove

## Commands

| Command             | What it does                                                      |
| ------------------- | ----------------------------------------------------------------- |
| `press rebrand`     | Gives a repository its new identity                               |
| `press verify`      | Tests a template in a private copy. Add `--json` for scripts.     |
| `press check-tools` | Checks that the programs your rules need are installed            |
| `press clean`       | Deletes the ignored files your rules list. Preview with `--show`. |

These options work with every command:

| Option         | What it does                                                          |
| -------------- | --------------------------------------------------------------------- |
| `--quiet`      | Prints only warnings, errors, and results you asked for               |
| `-v`, `-vv`    | Shows more detail about what `press` is doing                         |
| `--log-file`   | Also writes a debug log to a file. Choose it with `--log-file=<PATH>` |
| `--log-format` | Use `json` for logs that a program can read                           |
| `--no-color`   | Turns color off                                                       |

Run `press <command> --help` for every option, or read the
[command reference](https://github.com/smorinlabs/template-press-rs/blob/main/docs/reference/cli-reference.md).

`press rebrand` and `press verify` use these exit codes:

| Code | Meaning                                                                                     |
| ---- | ------------------------------------------------------------------------------------------- |
| `0`  | Success                                                                                     |
| `1`  | The check or a step failed, such as old names being found or a rule's command failing       |
| `2`  | Something must be fixed first, such as a missing file, bad settings, or uncommitted changes |

## Limits

- **Automatic name discovery covers Python, Node, and Rust.** It reads `pyproject.toml`, `package.json`,
  or `Cargo.toml`. Other projects need a `press/press-source.toml` that lists their names.
- **Names inside longer words need a look.** `press` treats `acme-widgets` as a different name from
  `acme-widget`, and does not always report it. Search for such names yourself.
- **Files in Git submodules are not searched.** `press verify` lists each submodule as `not verified`.
- **Keeping the package name while changing only the repository name** can fail when the two match
  ([#40](https://github.com/smorinlabs/template-press-rs/issues/40)).
- **It is a one-time change.** Later template updates don't reach projects you have already made.

## Help and contributing

- **Bugs and ideas:** [open an issue](https://github.com/smorinlabs/template-press-rs/issues).
- **Security problems:** follow the
  [security policy](https://github.com/smorinlabs/template-press-rs/blob/main/.github/SECURITY.md).
- **Code:** read the
  [contributing guide](https://github.com/smorinlabs/template-press-rs/blob/main/.github/CONTRIBUTING.md),
  then run `make bootstrap`, `just setup`, and `just check`.
- **Differences from the Python version:** see the
  [porting notes](https://github.com/smorinlabs/template-press-rs/blob/main/PORTING.md).

Still need the Python version? Run `uvx --from "template-press==5.0.0" tpress --help`. Installing it
alongside this version isn't recommended, because both provide a `press` command.

## License

Licensed under either [MIT](https://github.com/smorinlabs/template-press-rs/blob/main/LICENSE-MIT) or
[Apache-2.0](https://github.com/smorinlabs/template-press-rs/blob/main/LICENSE), at your option.
