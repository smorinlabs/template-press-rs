# CLI Reference (`press`)

`press` is the command-line program in `crates/cli`. `press <command> --help` prints the same options.

## Commands

| Command                    | What it does                                                                     |
| -------------------------- | -------------------------------------------------------------------------------- |
| `press rebrand`            | Gives a repository its new identity.                                             |
| `press verify`             | Tests a template in a private copy. Your repository is not changed.              |
| `press check-tools`        | Checks that the programs your rules run are installed. Runs none of them.        |
| `press clean`              | Deletes the ignored files that your `[[clean]]` rules list.                      |
| `press version`            | Prints the version, target platform, and compiler.                               |
| `press completion <SHELL>` | Prints a completion script for `bash`, `zsh`, `fish`, `elvish`, or `powershell`. |

`press provision` and `press status` are reserved for a later release. Today they only print an error
and exit with code `2`.

### `press rebrand`

| Option                     | Meaning                                                                                      |
| -------------------------- | -------------------------------------------------------------------------------------------- |
| `--target <PATH>`          | The repository to change. Required.                                                          |
| `--config <PATH>`          | The answers file, which holds the new names.                                                 |
| `--source-config <PATH>`   | Read the current names from this file instead of `press/press-source.toml`.                  |
| `--accept-discovery`       | Use the current names that `press` finds when the repository has no `press-source.toml`.     |
| `--accept-origin-mismatch` | Continue when Git's `origin` matches neither the current nor the new owner and repository.   |
| `--dry-run`                | Print the full plan and change nothing.                                                      |
| `--force`                  | Press again although a receipt exists, or allow a rename that the disk cannot do atomically. |
| `--allow-dirty`            | Allow uncommitted changes.                                                                   |
| `--keep-press`             | Keep `press` in the new project. Rules and markers stay.                                     |
| `--remove-press`           | Remove `press` from the new project, even if the template sets `enabled = false`.            |
| `--diagnostics-json`       | Print JSON when unlisted files stop a folder from being renamed.                             |

Before it changes the repository, `press rebrand` tries the new names in a private copy. If old names remain there, or the
new project would fail `press verify`, it exits with code `1` and writes nothing. `--dry-run` does the same. The commands in
`press/press-rules.toml` do not run in the copy, so a problem that a command may still fix is only a warning.

By default, `press rebrand` also removes `press` from the new project: its rules, its stubs, and whatever the template
lists in [`[self_remove]`](rules-reference.md#self_remove). If `press` finds something that
would still call it before it writes, it exits with code `2` and writes nothing. If a command leaves or writes such a call, it
exits with code `1` after files have changed. See
[when `press verify` passes and `press rebrand` fails](rules-reference.md#when-press-verify-passes-and-press-rebrand-fails).
Templates can turn removal off with `enabled = false`. `--keep-press` and `--remove-press` cannot be combined. `--dry-run` shows each
file to delete as `[remove ]` and each file to cut as `[cut    ]`.

In a project that `press` has removed itself from, `press rebrand`, `press verify`, and `press clean` exit with code `2`.

### `press verify`

| Option                  | Meaning                                            |
| ----------------------- | -------------------------------------------------- |
| `--target <PATH>`       | The template to test. Default: the current folder. |
| `-o, --output <FORMAT>` | `text` (default) or `json`.                        |
| `--json`                | Short for `--output json`.                         |

`press verify` fails with code `1` if a new project would still call a `press` that was removed. If `[[remove]]` or
`[[reset]]` rules delete or replace the only files with a name of the template, it warns. It fails if `press rebrand` then
refuses even names that are all alike, and no command can write the name again.

### `press check-tools` and `press clean`

Both need `--target <PATH>`. `press clean --show` lists what would be deleted and deletes nothing.

### `press version`

Takes `--json` and `-o, --output <FORMAT>`, like `press verify`. `press --version` prints one line,
such as `press 6.1.0`.

## Options for every command

These work before or after the command name.

| Option                  | Environment variable | Meaning                                                             |
| ----------------------- | -------------------- | ------------------------------------------------------------------- |
| `-q, --quiet`           | —                    | Print only warnings, errors, and results you asked for.             |
| `-v, --verbose`         | —                    | Show more detail: `-v` info, `-vv` debug, `-vvv` trace.             |
| `--debug`               | —                    | Log everything, with the source file, line, and thread.             |
| `--log-level <LEVEL>`   | `PRESS_LOG_LEVEL`    | `off`, `error`, `warn` (default), `info`, `debug`, or `trace`.      |
| `--log-format <FORMAT>` | `PRESS_LOG_FORMAT`   | `auto` (default), `console`, or `json`.                             |
| `--log-file[=<PATH>]`   | `PRESS_LOG_FILE`     | Also write a debug log to a file.                                   |
| `--color <WHEN>`        | —                    | `auto` (default), `always`, or `never`. Applies to errors and logs. |
| `--no-color`            | —                    | Same as `--color never`.                                            |
| `-V, --version`         | —                    | Print the version and exit.                                         |
| `-h, --help`            | —                    | Print help and exit.                                                |

`--quiet` never hides a failure or a `not verified` line. Results you request with `--json`, `--dry-run`, `--show`, or
`press check-tools` are still printed.

With `--color auto`, `press` also follows `NO_COLOR`, `FORCE_COLOR`, and `CLICOLOR_FORCE`.
[Logging](../tasks/logging.md) explains the log options.

## Exit codes

| Code  | Meaning                                                                                    |
| ----- | ------------------------------------------------------------------------------------------ |
| `0`   | Success.                                                                                   |
| `1`   | The check or a step failed, such as old names being found or a rule's command failing.     |
| `2`   | Something must be fixed first, such as a wrong option, a bad file, or uncommitted changes. |
| `130` | Interrupted with Ctrl-C (`SIGINT`).                                                        |
| `143` | Stopped by `SIGTERM`.                                                                      |

Errors go to stderr and start with `error:`. Some are followed by a `hint:` line. If the command line
itself is wrong and you passed `--json`, the error is a JSON object instead:

```json
{ "error": { "message": "…", "hint": "…" } }
```

The `hint` key is left out when there is no hint.

`press verify --json` prints one object to stdout whenever the command line is valid. If it cannot run the check, the
object has `"verified": false` and the same `error` key.

For worked examples, see `EXAMPLECLI.md` at the repository root. For the files that `press` reads,
see the [Rules Reference](rules-reference.md).
