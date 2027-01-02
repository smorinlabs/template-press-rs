# Rules Reference (`press/press-rules.toml`)

A template can have a `press/press-rules.toml` file. It describes everything that is more than a plain
rename: names to leave alone, files to delete, lockfiles to rebuild, and so on. The file is optional.
An unknown table or key is an error, so a typing mistake cannot be ignored silently.

> [!IMPORTANT]
> `[[regenerate]]` and `[[edit]]` rules run commands. Read a template's rules before you press it.

| Table             | Use it to                                                    |
| ----------------- | ------------------------------------------------------------ |
| `[rules]`         | Set languages, protected names, and files to leave alone     |
| `[[replace]]`     | Rewrite a name inside a longer word                          |
| `[[reset]]`       | Replace a file's content with a fresh start                  |
| `[[remove]]`      | Delete files that only the template needs                    |
| `[[edit]]`        | Change a file with a command                                 |
| `[[regenerate]]`  | Rebuild a generated file or folder                           |
| `[[clean]]`       | List ignored files that `press clean` may delete             |
| `[[cargo_split]]` | Turn a Rust crate name without hyphens into one with hyphens |
| `[self_remove]`   | List what belongs to `press`, so that a new project loses it |
| `[verify]`        | Adjust what `press verify` checks                            |

`press rebrand` works in this order: it rewrites and resets file content, renames paths, deletes
`[[remove]]` files and the files and blocks in `[self_remove]`, runs `[[edit]]` commands, runs
`[[regenerate]]` commands, and then searches for leftover names. It writes the receipt, and deletes its own
rules last.

File paths in rules use the template's **current** names. `press` translates them after a rename.

## `[rules]`

```toml
[rules]
languages = ["python"]
keep_names = ["acme-widget-action"]
extra_exclude_files = ["docs/history.md"]
verify_ignore = ["history.md"]
```

| Key                        | Meaning                                                                                                |
| -------------------------- | ------------------------------------------------------------------------------------------------------ |
| `languages`                | Which of `python`, `node`, and `rust` to check. Required when the repository describes more than one.  |
| `keep_names`               | Exact names that belong to other projects. They are never rewritten or reported.                       |
| `extra_exclude_files`      | Files whose content is not rewritten. Paths start at the repository root. `{package_name}` is allowed. |
| `extra_exclude_dirs`       | File or folder names to skip at any depth, such as `vendor`. Not a path with slashes.                  |
| `verify_ignore`            | File or folder names, at any depth, to leave out of the search for leftover names.                     |
| `substring_rewrite_fields` | Names to replace even inside longer words. Use it only for a name that cannot occur by accident.       |
| `display_forms`            | Which forms of `display_name` to rewrite: `spaced`, `pascal`, `camel`. Default: all three.             |

These folders are always skipped: `.git`, `node_modules`, `.venv`, `dist`, `build`, `__pycache__`, and
`.pytest_cache`. The content of root `uv.lock`, `bun.lock`, `package-lock.json`, and `CHANGELOG.md` is
never rewritten. Use `[[regenerate]]` or `[[reset]]` for those files.

Every file in `extra_exclude_files` also needs a `[[regenerate]]`, `[[reset]]`, or `[[remove]]` rule, or an
entry in `verify_ignore`. Otherwise `press` refuses the rules. Use `verify_ignore` if the file may keep old names.

`substring_rewrite_fields` takes the field names listed under `[[replace]]`, except `display_name`. For
joined names such as `AcmeWidgetClient`, use `display_name_pascal`.

## `[[replace]]`

`press` only replaces whole names. This rule handles a name that is part of a longer word:

```toml
[[replace]]
pattern = "{app_name}Config"
files = ["src/**"]
reason = "Configuration class name"
```

| Key       | Default    | Meaning                                                     |
| --------- | ---------- | ----------------------------------------------------------- |
| `pattern` | required   | The text to find. It must contain at least one placeholder. |
| `reason`  | required   | Why the rule exists.                                        |
| `files`   | every file | File patterns that limit where the rule applies.            |
| `content` | `true`     | Apply the rule inside files.                                |
| `paths`   | `false`    | Apply the rule to file and folder names.                    |

`press` fills in the pattern with the current names to get the text to find, and with the new names to
get the text to write. The placeholders are `{package_name}`, `{repo_name}`, `{app_name}`,
`{app_name_upper}`, `{display_name}`, `{npm_name}`, `{cli_name}`, `{author}`, `{email}`, and `{owner}`.

Rust projects have three more, where `<role>` is a key in `cargo_names`:

| Placeholder                  | Example for the crate `acme-core` |
| ---------------------------- | --------------------------------- |
| `{cargo_exact_<role>}`       | `acme-core`                       |
| `{cargo_ident_<role>}`       | `acme_core`                       |
| `{cargo_ident_<role>_upper}` | `ACME_CORE`                       |

## `[[reset]]`

```toml
[rules]
extra_exclude_files = ["README.md"]

[[reset]]
file = "CHANGELOG.md"
stub = "# Changelog\n"

[[reset]]
file = "README.md"
stub_file = "press/stubs/readme.md"
```

Give exactly one of `stub`, the new text, or `stub_file`, a file that holds it. The reset file must also be
listed in `extra_exclude_files`, unless it is one of the files that are never rewritten.

In `file` and `stub_file`, write `{package_name}` instead of the package name, as in `src/{package_name}/version.txt`.
The rules are not rewritten, so a path with the old name would not work in the new project, and `press rebrand` refuses it.

## `[[remove]]`

```toml
[[remove]]
dir = "docs/maintainers"
reason = "Notes for template maintainers"
```

Give exactly one of `file` or `dir`, and a `reason`. Patterns such as `*` are not allowed. The files must
be committed to Git and have no uncommitted changes, even with `--allow-dirty`. For a folder, `press`
deletes the files that Git tracks and then any folder left empty.

`press` deletes the files before it runs any command. Both `press verify` and `press rebrand` refuse a command if an
argument is the path of such a file, or if a simple `sh -c` script surely fails without it. Examples are
`cat docs/notes.md` and `cd docs && cat notes.md`. A link to the file counts too. If a command only may need the file,
both print a warning. Examples are `if` and `||`, file patterns such as `docs/*.md`, variables such as `docs/$NAME.md`,
options such as `--exclude=docs`, and everything after another program, such as `npm run build && node dist/cli.js`.

The same applies to `[self_remove] files`. Those files may also not come back, so both commands refuse a script that
surely writes one, and print a warning if it may write one.

`press` does not find a path that is joined to a short option, such as `-fdocs/notes.md`. Write `-f docs/notes.md`.

A rule may delete a crate of a Cargo workspace if a pattern in `members`, such as `crates/*`, still matches another
crate. Both commands refuse the rules if `members`, `default-members`, or a path dependency names the deleted crate, or
if the pattern matches nothing any more, because Cargo could not load the new project. If an `[[edit]]` or
`[[regenerate]]` command changes that `Cargo.toml`, both only print a warning, because `press verify` runs no commands.
If the command does not remove the entry, `press rebrand` fails. The same applies to crates in `[self_remove] files`,
where a block can also remove the entry.

## `[[edit]]`

```toml
[[edit]]
file = "pyproject.toml"
command = ["uv", "version", "0.1.0", "--frozen"]
expect = 'version = "0.1.0"'
```

| Key       | Meaning                                                                                                      |
| --------- | ------------------------------------------------------------------------------------------------------------ |
| `file`    | The file to change. Git must track it, and it must have no uncommitted changes. `{package_name}` is allowed. |
| `command` | The program and its arguments. No shell is used.                                                             |
| `expect`  | Text that the file must contain afterwards. Otherwise the press fails.                                       |
| `env`     | Names of environment variables to pass to the command.                                                       |

Don't list the file in `extra_exclude_files`, and don't edit a `.gitignore` this way.

## `[[regenerate]]`

```toml
[rules]
extra_exclude_files = ["Cargo.lock"]

[[regenerate]]
file = "Cargo.lock"
command = ["cargo", "update", "--workspace", "--offline"]
env = ["CARGO_HOME", "RUSTUP_HOME"]
```

| Key             | Default    | Meaning                                                                                     |
| --------------- | ---------- | ------------------------------------------------------------------------------------------- |
| `file` or `dir` | required   | The file or folder to rebuild. Give one of them. `{package_name}` is allowed.               |
| `command`       | required   | The program and its arguments. No shell is used.                                            |
| `env`           | none       | Names of environment variables to pass to the command.                                      |
| `scan`          | `"strict"` | `"boundary"` searches the result for whole names only. Use it for lockfiles full of hashes. |
| `verify_exempt` | `false`    | Let `press verify` skip this file or folder. It then needs a `reason`.                      |
| `reason`        | none       | Why `verify_exempt` is set.                                                                 |

A rebuilt `file` must be listed in `extra_exclude_files`, unless it is one of the files that are never
rewritten. A `dir` is deleted and rebuilt, and needs no such entry. The command must not change anything
else in the repository.

After the command, `press rebrand` searches the result for the old names and fails if it finds one. The result must be
text in UTF-8, or in UTF-16 with a byte order mark. `press verify` cannot see this, because it does not run the command.

If a folder follows the package name, write `dir = "generated/{package_name}"`. A literal path such as
`generated/acme_widget` would keep the old package name in every generated file path. When the final scan
would reject that name, `press verify` flags the rule and `press rebrand` stops before writing. A project
that keeps its package name can still use the literal path.

No other rule may list a path inside the generated folder. This must also be true for the new package name, which
`press verify` cannot know. If a rule lists `generated/new_name/notes.md` and the new package name is `new_name`, only
`press rebrand` refuses it, before it writes anything. Choose another package name, or change the path in the rule.

`press verify` never runs these commands, or those of `[[edit]]`. It lists each one as not verified, so a wrong
`expect` or a failing command shows up only in a real press. It also skips `uv.lock`, `bun.lock`,
`package-lock.json`, and `pnpm-lock.yaml` when a rule rebuilds them.

Commands for `[[edit]]` and `[[regenerate]]` run in the repository with a small set of environment
variables. Anything else, such as a custom `CARGO_HOME`, has to be named in `env`.

## `[[clean]]`

```toml
[[clean]]
paths = ["build/output", "src/{package_name}/__pycache__"]
```

`press clean` deletes only files that Git ignores and does not track. Each path names one file or folder.
Patterns such as `*` are not allowed. `press rebrand` never cleans by itself.

## `[[cargo_split]]`

Experimental. A crate named `acme` uses the same spelling everywhere. A new name such as `zeta-gadget` needs
two: `zeta-gadget` in `Cargo.toml` and `zeta_gadget` in Rust code. `press` refuses that change unless the
template opts in:

```toml
[[cargo_split]]
role = "core"
package_files = ["README.md"]
identifier_files = ["docs/api.md"]
```

| Key                | Meaning                                                                 |
| ------------------ | ----------------------------------------------------------------------- |
| `role`             | The crate's key in `cargo_names`.                                       |
| `package_files`    | Files, other than manifests, that take the spelling with hyphens.       |
| `identifier_files` | Files, other than `.rs` files, that take the spelling with underscores. |

`press` chooses the spelling in manifests and `.rs` files. It stops before changing anything if it cannot
tell which spelling fits. Run `cargo test` after the press.

## Rules for one platform

`[[reset]]`, `[[remove]]`, `[[edit]]`, `[[regenerate]]`, and `[[clean]]` accept `platforms`, a list of
`"darwin"` (macOS), `"linux"`, and `"win32"` (Windows). Without it, the rule applies everywhere:

```toml
[[regenerate]]
file = "bun.lock"
command = ["scripts/rebuild-lock.sh"]
platforms = ["darwin", "linux"]
```

Two rules may not write the same file on the same platform.

## `[self_remove]`

A project made from a template is usually not a template itself, so it does not need `press`. By default,
`press rebrand` therefore removes `press` from the new project. This table lists what to remove:

```toml
[self_remove]
files = [".github/workflows/press-verify.yml"]
blocks = ["Justfile", "lefthook.yml"]
```

| Key       | Default | Meaning                                                    |
| --------- | ------- | ---------------------------------------------------------- |
| `enabled` | `true`  | Whether `press rebrand` removes `press` if no flag is set. |
| `files`   | none    | Whole files to delete.                                     |
| `blocks`  | none    | Files with marked sections to cut.                         |

Without this table, or without a rules file, removal is still on, with nothing listed. If the projects made from your
template are templates too, turn it off:

```toml
[self_remove]
enabled = false
```

For one run, `press rebrand --keep-press` keeps `press`, and `press rebrand --remove-press` removes it even with
`enabled = false`. With `--keep-press`, the markers stay in the files, and `[[remove]]` and `[[edit]]` rules still run.

### What is removed

- **Your `files` and `blocks`.** Patterns such as `*` are not allowed.
- **`press/press-rules.toml`**, and every `stub_file` in `press/stubs/` that a `[[reset]]` rule names. Don't list these.

`press` keeps `press/press-source.toml` and `press/press-receipt.toml`, which record where the project came from. It
also keeps every other file in `press/`, such as a pinned requirements file, unless you list it. It names the files it
leaves there. A stub stored outside `press/stubs/` is deleted only if you list it.

Git must track every file that `press` cuts or deletes, and none may have uncommitted changes, even with `--allow-dirty`.
`press verify` does not check this.

A file in `files` cannot also be in `blocks`, or belong to a `[[reset]]`, `[[remove]]`, `[[edit]]`, or `[[regenerate]]`
rule. A file in `blocks` can belong to an `[[edit]]` rule, but not to the other three. The manifest of a declared
language, such as `Cargo.toml`, cannot be in `files`. `.gitignore`, `.gitattributes`, and `.gitmodules` cannot be in
either list.

### Markers

Put these two comments around the lines that only the template needs:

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

`press` deletes both marker lines and everything between them. A marker must be alone on its line, in a `#`, `//`, or
`<!-- -->` comment. Other text that mentions a marker is left alone.

It is an error if a marker is missing its partner, if markers are nested, or if a file in `blocks` has no marker.
`press` also refuses new names that would change which lines are markers.

Markers cut whole lines and cannot replace text. Some places need a change to the template first:

- **Several items on one line,** such as `["target", "book", "press/stubs"]`. Put the item on its own line.
- **JSON,** which has no comments. Reword the text so that it is true with and without `press`. An `[[edit]]` rule can
  also remove it, but that rule runs with `--keep-press` too.
- **A sentence, a table row, or a numbered step** that mentions `press`. Reword it, or move it to a paragraph of its own.
- **Tests that share a file with tests that must stay.** Move them to their own file, and list it in `files`.

A cut can leave code that a formatter would change, such as a list that now fits on one line or two blank lines in
a row. Run your formatter after pressing. At the end of a file, put the blank line before the block inside the markers.
Otherwise the new project ends with a blank line.

### Calls that are left

Before it writes anything, `press` searches the planned result for text that still needs what it removes:

- `press verify`, `press clean`, and `press check-tools`, also as `template-press verify`, with a version such as
  `template-press@7.1.0`, or with options before the command
- `press-verify`, `press-rules.toml`, and `press/stubs`
- the path of every file in `files` and of every stub, but not of files that `[[remove]]` rules delete
- `template-press` in files that list dependencies: `pyproject.toml`, `package.json`, `Cargo.toml`, `mise.toml`,
  `.flox/env/manifest.toml`, `requirements*.txt`, `requirements*.in`, `uv.lock`, `bun.lock`,
  `package-lock.json`, `pnpm-lock.yaml`, and `Cargo.lock`

| Where the text is            | What happens                                                                      |
| ---------------------------- | --------------------------------------------------------------------------------- |
| Any file except Markdown     | `press rebrand` exits with `2` and writes nothing. `press verify` exits with `1`. |
| Markdown                     | A warning, with the number of lines in each file. An old sentence breaks nothing. |
| `press rebrand`, in any file | A warning. It is a setup instruction, and a finished project does not run it.     |
| The file of an `[[edit]]`    | Listed as "may remain", because the command may still remove the text.            |

After all commands have run, `press rebrand` searches the files of `[[edit]]` rules and the output of `[[regenerate]]` rules
for such text again. It does not do this for other files that a command changes. `press verify` runs no commands, so it can
pass although this search fails. See [When `press verify` passes and `press rebrand` fails](#when-press-verify-passes-and-press-rebrand-fails).

If the search finds something, add the file to `files`, mark the lines, or reword them. Someone who only uses the
template can run `press rebrand --keep-press`.

The search looks at text, not at what the text does. This has limits:

- A comment also counts, so reword it. One exception: a line that starts with `#` may name `template-press` in a file that
  lists dependencies.
- A longer path also counts. If `tools/check.sh` is listed, `tools/check.sh.bak` is found too.
- A call that a script builds from variables is not found.
- Symbolic links are not searched, and neither are files that are not text in UTF-8 or UTF-16.

### Commands that need a removed file

`press` deletes the listed files before the commands of `[[edit]]` and `[[regenerate]]` rules run. It therefore refuses
a command if one of its arguments names a listed file by its path, or reaches it through a link in the repository.
`press verify` and `press rebrand` both exit with `2`. Keep a script that a rule runs out of `files`.

If an argument contains only the name of a listed file, or starts a Python module with `-m`, `press` cannot tell which
file is meant. It prints a warning and continues. `press rebrand` may then fail.

This check has limits as well:

- A path that is only mentioned is refused too, as in `git show HEAD:tools/check.sh` or `--exclude=tools/check.sh`.
- A command that builds the name while it runs is not found.

### When `press verify` passes and `press rebrand` fails

`press verify` runs no commands and allows uncommitted changes, so it cannot find every problem. These cases are known:

| What happens                                                                                              | `press rebrand`                     | Files changed? | Does `press verify` warn?                   | What to do                                               |
| --------------------------------------------------------------------------------------------------------- | ----------------------------------- | -------------- | ------------------------------------------- | -------------------------------------------------------- |
| The file of an `[[edit]]` rule still calls `press` after the command. Markdown files only give a warning. | Exits with `1`                      | Yes            | Yes: "these calls to press may remain"      | Remove the text, mark it, or make the command remove it. |
| A command creates a file from `files` again.                                                              | Exits with `1`                      | Yes            | No                                          | Change the command, or take the file out of `files`.     |
| A `[[regenerate]]` command writes a call to `press` into a file that is not Markdown.                     | Exits with `1`                      | Yes            | No. It only lists the file as not verified. | Change what the command writes.                          |
| The file of an `[[edit]]` rule does not contain the `expect` text after the command.                      | Exits with `1`                      | Yes            | No. It only lists the command as not run.   | Correct the command or the `expect` text.                |
| A command needs a file from `files`, and an argument contains only its name or a Python module.           | Exits with `1` if the command fails | Yes            | Yes: "may need"                             | Take the file out of `files`, or change the command.     |
| A command needs a file from `files`, but builds its name while it runs.                                   | Exits with `1` if the command fails | Yes            | No                                          | Take the file out of `files`.                            |
| Git does not track a file from `files` or `blocks`.                                                       | Exits with `2`                      | No             | No                                          | Commit the file.                                         |
| A file from `files` or `blocks` has uncommitted changes.                                                  | Exits with `2`                      | No             | No                                          | Commit or undo the changes.                              |

Other cases may exist. To be sure, press a copy of your template in CI.

If files were changed, there is no receipt. `press` usually prints the command that restores the repository. It does not print
it if a `[[regenerate]]` command fails or its output is refused. You can then run the same command yourself, with the path of your repository:

```bash
git -C ./my-project checkout -- . && git -C ./my-project clean -fd
```

**This also discards your own work.** It undoes every change that is not staged or committed, and deletes every untracked file
and folder that Git does not ignore. Save what you need first.

### Afterward

The new project has no rules, so most commands stop there:

- `press verify` and `press clean` exit with `2` and say that `press` removed itself.
- `press check-tools` still works.
- `press rebrand` refuses, even with `--force`. Start another project from a fresh copy of the template. To use `press`
  in this project anyway, restore the rules file and its stubs from Git. The message says how to find the right commit.

If `press-verify` is a required status check on GitHub, remove it from the settings of the new repository. GitHub would
wait forever for a check that no longer exists.

The receipt, `press/press-receipt.toml`, records the removal:

| Entry                                  | Meaning                                                      |
| -------------------------------------- | ------------------------------------------------------------ |
| `self_removed` in `[press]`            | `true` if `press` deleted its rules file. Absent otherwise.  |
| `press_files` in `[press.self_remove]` | The rules file and the stubs.                                |
| `blocks` in `[press.self_remove]`      | The files that were cut.                                     |
| `[[press.remove]]`                     | Your `files`, together with the files of `[[remove]]` rules. |

If the last step cannot delete a file, `press rebrand` exits with `1`. It says that the rebrand is complete and lists the
files. Delete them by hand.

## `[verify]`

```toml
[rules]
extra_exclude_dirs = ["vendor"]

[verify]
extra_fields = ["email"]

[[verify.ignore]]
field = "app_name"
file = "vendor/legacy.py"
reason = "Code from another project"
```

| Key                 | Default  | Meaning                                                                              |
| ------------------- | -------- | ------------------------------------------------------------------------------------ |
| `extra_fields`      | none     | More names for `[[verify.ignore]]` and the strict search, such as `author`.          |
| `substring_fields`  | none     | Names to find even inside longer words.                                              |
| `equal_fields`      | `"warn"` | What to do when two of the template's names are the same. `"error"` fails the check. |
| `[[verify.ignore]]` | none     | Leftover names to accept, in files that `press` does not rewrite.                    |

`press verify` always searches for `app_name`, `package_name`, `repo_name`, and `owner`, and for optional
names such as `display_name` when the template declares them. It also reports any other value that `press`
should have replaced, such as the author or the email address in a folder from `extra_exclude_dirs`. It does not
look for the author or email address in the folders that are always skipped, such as `dist`. To accept an author's name, list `author` in `extra_fields` and add a `[[verify.ignore]]` entry, or add the folder to `verify_ignore`.

Text files in UTF-16 are searched if they start with a byte order mark. `press` does not rewrite them.

It also checks the rules as `press rebrand` does, and fails if `press rebrand` would refuse them. This includes
projects that `press` made, which must work as templates too. Two things differ:

- Uncommitted changes are allowed.
- A program that is not installed gives only a warning.

In a template, it also fails if the path of an `[[edit]]`, `[[reset]]`, or `[[regenerate]]` rule, or a `stub_file`,
contains a name that `press` replaces, because the rule would not find the file in the new project. Write
`{package_name}` for the package name. There is no placeholder for the repository name. `press rebrand` accepts such a rule only if that name stays the same.

### What a pass does not cover

`press verify` prints a `not verified` line for everything it skipped. With `--json`, the same information is in these keys:

| Key                      | Meaning                                                                                                                                                                    |
| ------------------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `exempt`                 | Files that were not searched because a command rebuilds them.                                                                                                              |
| `commands_not_run`       | The `[[edit]]` and `[[regenerate]]` rules, whose commands never run.                                                                                                       |
| `ignored_paths`          | Each `verify_ignore` name that matched, and how many files it hides.                                                                                                       |
| `missing_programs`       | Programs that `press rebrand` needs and this computer does not have.                                                                                                       |
| `unavailable_submodules` | Git submodules, whose files are never searched. `press` cannot move one, so it refuses a path that it would have to rename.                                                |
| `rules_checked`          | `true` when the rules were checked. Absent if the check stopped earlier.                                                                                                   |
| `identity_problems`      | Names in `press/press-source.toml` that do not match the project. Present only in that case.                                                                               |
| `rule_problems`          | Why `press rebrand` would refuse the rules. Present only in that case.                                                                                                     |
| `leftover_calls`         | Text that still needs a removed `press`: `path`, `line`, `text`, and `kind`, which is `blocking`, `warning`, or `may_remain`. Present only if there is some.               |
| `command_warnings`       | Commands that may need a removed file: `rule`, `file`, `argument`, and `listed_file`. Present only if there are some.                                                      |
| `name_warnings`          | Names that a new project has only if a command writes them. Present only in that case.                                                                                     |
| `warnings`               | Problems with deleted Cargo crates that a command may still fix. Present only in that case.                                                                                |
| `after_removal`          | Why the template fails the check without its `[self_remove]` files and blocks. Without `--json`, this is printed after `after removing press:`. Present only in that case. |
| `name_shapes`            | Whether `press rebrand` accepts one word for every name, and unrelated names.                                                                                              |

`press verify` gives the copy made-up names, which are equal where the template's own names are equal. It then tries two
more shapes: one word for every name, and names that are unrelated. If `press rebrand` would refuse a shape,
`press verify` prints a warning and still passes. If it would refuse any names, because of leftover ignored files for
example, the warning says that instead. It does not try them in a project that `press` made, after a failure,
or when the template declares `cargo_names`.

If `press` removes itself from new projects, `press verify` checks the template twice: first with every file, as
`--keep-press` leaves it, and then without the files and blocks that [`[self_remove]`](#self_remove) lists.

A `[[verify.ignore]]` entry may accept a name in a file that `[[regenerate]]` builds. If the new project has that name
nowhere else, for example because `[self_remove]`, `[[remove]]`, or `[[reset]]` takes away the other places,
`press verify` prints a warning and still passes. `press rebrand` fails if the command does not write the new name.

If Git tracks a file that an ignore rule matches, and `press` renames that file, `press verify` passes but
`press rebrand` fails. Delete the ignore rule, or add an exception such as `!/src/` for the file.

A pass also does not prove that `press rebrand` works. See
[When `press verify` passes and `press rebrand` fails](#when-press-verify-passes-and-press-rebrand-fails).

A pass does not prove that a new project builds. To test that, press a copy, format it, then build it and run its tests.

Each `[[verify.ignore]]` entry needs a `file` and at least one of `field` or `value`. It can be narrowed:

| Key       | Meaning                                                                                   |
| --------- | ----------------------------------------------------------------------------------------- |
| `anchor`  | Text that the line must contain.                                                          |
| `line`    | The line number, starting at 1.                                                           |
| `ordinal` | Which match on that line, starting at 0.                                                  |
| `force`   | Keep the entry without an error when it matches nothing. Otherwise an unused entry fails. |
| `reason`  | Why the name may stay.                                                                    |

In a new project that `press` made, an unused entry only prints a note, because the old name it accepted is gone.

## Moving to 8.0.0

This section is for authors of templates made for an earlier version. Before 8.0.0, `press` stayed in every new project.

Changing only the version makes `press verify` fail until the `[self_remove]` table is complete, because a new project
would still call `press`. Earlier versions do not know this table and refuse it. Change the version and add the table in
the same pull request.

If your template runs the latest version, for example with `template-press@latest`, its checks fail as soon as 8.0.0 is
published, and `press rebrand` refuses to make a project. To avoid that, limit the version first, for example with
`template-press<8`. Remove the limit in the pull request that adds the table.

1. Update `press` to 8.0.0 everywhere the template names a version.
2. Decide whether new projects are templates too. If they are, set `enabled = false` and stop here.
3. Run `press verify`. It lists every file and line that still calls `press`.
4. List whole files in `files`, mark the other lines and list their files in `blocks`, or reword the text. Repeat until
   `press verify` passes.
5. Read the warnings about Markdown files. Look for setup pages that make `press-verify` a required check, and for
   instructions to run `press verify` after pressing. Check the stubs too.
6. Change tests that press a copy of the template. `press verify` no longer works in the new project, and the stubs are
   gone.
7. Press a copy, format it, build it, and run its tests. Tests that read a file you cut can still fail.

A template whose `app_name` is `press` cannot use `blocks`, because pressing would also rewrite the word in the
markers.
