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
| `[verify]`        | Adjust what `press verify` checks                            |

`press rebrand` works in this order: it rewrites and resets file content, renames paths, deletes
`[[remove]]` files, runs `[[edit]]` commands, runs `[[regenerate]]` commands, and then searches for
leftover names.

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

In `file`, write `{package_name}` instead of the package name, as in `src/{package_name}/version.txt`. The rules are
not rewritten, so a path with the old name would not work in the new project, and `press rebrand` refuses it.

## `[[remove]]`

```toml
[[remove]]
dir = "docs/maintainers"
reason = "Notes for template maintainers"
```

Give exactly one of `file` or `dir`, and a `reason`. Patterns such as `*` are not allowed. The files must
be committed to Git and have no uncommitted changes, even with `--allow-dirty`. For a folder, `press`
deletes the files that Git tracks and then any folder left empty.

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

If a folder follows the package name, write `dir = "generated/{package_name}"`. A literal path such as
`generated/acme_widget` would keep the old package name in every generated file path. When the final scan
would reject that name, `press verify` flags the rule and `press rebrand` stops before writing. A project
that keeps its package name can still use the literal path.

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

In a template, it also fails if the path of an `[[edit]]`, `[[reset]]`, or `[[regenerate]]` rule contains a name that
`press` replaces, because the rule would not find the file in the new project. Write `{package_name}` for the package
name. There is no placeholder for the repository name. `press rebrand` accepts such a rule only if that name stays the same.

### What a pass does not cover

`press verify` prints a `not verified` line for everything it skipped. With `--json`, the same information is in these keys:

| Key                      | Meaning                                                                                                                     |
| ------------------------ | --------------------------------------------------------------------------------------------------------------------------- |
| `exempt`                 | Files that were not searched because a command rebuilds them.                                                               |
| `commands_not_run`       | The `[[edit]]` and `[[regenerate]]` rules, whose commands never run.                                                        |
| `ignored_paths`          | Each `verify_ignore` name that matched, and how many files it hides.                                                        |
| `missing_programs`       | Programs that `press rebrand` needs and this computer does not have.                                                        |
| `unavailable_submodules` | Git submodules, whose files are never searched. `press` cannot move one, so it refuses a path that it would have to rename. |
| `rules_checked`          | `true` when the rules were checked. Absent if the check stopped earlier.                                                    |
| `identity_problems`      | Names in `press/press-source.toml` that do not match the project. Present only in that case.                                |
| `rule_problems`          | Why `press rebrand` would refuse the rules. Present only in that case.                                                      |
| `name_shapes`            | Whether `press rebrand` accepts one word for every name, and unrelated names.                                               |

`press verify` gives the copy made-up names, which are equal where the template's own names are equal. It then tries two
more shapes: one word for every name, and names that are unrelated. If `press rebrand` would refuse a shape,
`press verify` prints a warning and still passes. If it would refuse any names, because of leftover ignored files for
example, the warning says that instead. It does not try them in a project that `press` made, after a failure,
or when the template declares `cargo_names`.

A pass does not prove that a new project builds. To test that, press a copy, then build it and run its tests.

Each `[[verify.ignore]]` entry needs a `file` and at least one of `field` or `value`. It can be narrowed:

| Key       | Meaning                                                                                   |
| --------- | ----------------------------------------------------------------------------------------- |
| `anchor`  | Text that the line must contain.                                                          |
| `line`    | The line number, starting at 1.                                                           |
| `ordinal` | Which match on that line, starting at 0.                                                  |
| `force`   | Keep the entry without an error when it matches nothing. Otherwise an unused entry fails. |
| `reason`  | Why the name may stay.                                                                    |

In a new project that `press` made, an unused entry only prints a note, because the old name it accepted is gone.
