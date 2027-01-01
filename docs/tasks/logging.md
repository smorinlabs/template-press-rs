# Logging

`press` prints its results to stdout, and logs, warnings, and errors to stderr. So you can redirect one
without the other.

## See more, or less

```bash
press verify -v                 # the main steps
press verify -vv                # details, such as which files were checked
press rebrand --target ./my-app --config answers.toml --quiet
```

If several settings choose a level, the first one in this list wins:

1. `--debug`, which logs everything with source locations
2. `--log-level`
3. `--quiet`, which logs errors only
4. `-v`, `-vv`, or `-vvv`
5. The `PRESS_LOG_LEVEL` environment variable
6. The default, `warn`

`--quiet` also hides the normal output on stdout. It still prints warnings about your repository, errors,
and results you request with `--json`, `--dry-run`, or `--show`.

## Log to a file

```bash
press verify --log-file                  # the default file
press verify --log-file=./press.log      # a file you choose
```

The `=` is required. You can also set `PRESS_LOG_FILE` to a path, or to an empty value for the default file.
The option wins over the variable. The default file is `press.log` in your state folder: `$XDG_STATE_HOME/press`, or
`~/.local/state/press` if that variable is not set. On Windows, it is in the application data folder.

The file always gets debug detail, whatever the level on stderr. On macOS and Linux, only you can read it. It
rotates at 10 MiB, and `press` keeps 5 older files.

## Log format

With `--log-format auto`, logs are readable lines in a terminal, and JSON (one object per line) when stderr is
redirected. Use `--log-format console` or `--log-format json` to choose. `PRESS_LOG_FORMAT` does the same.

## What logs contain

Logs name files, rules, programs, exit codes, and how long steps took. They leave out the arguments of rule
commands. Values whose field name contains `token`, `password`, `secret`, `authorization`, `api_key`,
`apikey`, `credential`, or `cookie` are replaced with `[REDACTED]`.

If `press` fails unexpectedly, it adds a record to `press_crash.jsonl` in the same state folder. The record
holds the time, version, process ID, and error messages, but not your command line or environment.
