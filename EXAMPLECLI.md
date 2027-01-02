# `press` Examples

Examples of each command. The [CLI Reference](docs/reference/cli-reference.md) lists every option, and the
[README](README.md) walks through a first project.

## Give a repository a new identity

Put the new names in an answers file:

```toml
# press-answers.toml
[answers]
package_name = "orbit_tools"
repo_name = "orbit-tools"
app_name = "orbit"
author = "Jane Dev"
email = "jane@example.com"
owner = "janedev"
```

Preview, then apply:

```bash
press rebrand --target ./orbit-tools --config press-answers.toml --dry-run
press rebrand --target ./orbit-tools --config press-answers.toml
```

If the template has no `press/press-source.toml`, add `--accept-discovery` to use the names that `press`
finds.

`press` removes itself from the new project. To keep it, because the new project is a template too:

```bash
press rebrand --target ./orbit-tools --config press-answers.toml --keep-press
```

If this is true for every project made from your template, put this in `press/press-rules.toml` instead:

```toml
[self_remove]
enabled = false
```

## Test a template

```bash
press verify                          # the current folder
press verify --target ./my-template
press verify --json                   # for scripts
press verify --quiet                  # only the exit code, warnings, and errors
```

## Prepare to press

```bash
press check-tools --target ./my-template    # are the programs in the rules installed?
press clean --target ./my-template --show   # which ignored files would be deleted?
press clean --target ./my-template
```

## Find out what went wrong

```bash
press verify -vv                            # debug details on stderr
press verify --log-file=./press.log         # the same details in a file
press verify --log-format json 2> log.jsonl # logs as JSON
```

## Version and shell completion

```bash
press --version
press version --json                        # version, platform, and compiler
press completion zsh > ~/.zfunc/_press
press completion fish > ~/.config/fish/completions/press.fish
```

## Use it in a script

```bash
if press verify --quiet; then
  echo "template is clean"
else
  echo "press verify failed with exit code $?"
fi
```

Exit code `1` means that the check failed, and `2` means that something must be fixed before it can run.
