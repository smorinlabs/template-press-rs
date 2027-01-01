# Getting Started

This tutorial sets up a fresh clone of `template-press`, runs every check, and tries `press` on the
repository itself. To use `press` on your own project, start with the README instead.

## 1. Prerequisites

- macOS or Linux
- Git and Bash
- A C linker (`xcode-select --install` on macOS, `build-essential` on Debian and Ubuntu)
- `curl`, which `make bootstrap` uses to install `rustup` and `just` if they are missing

## 2. Set up

```bash
git clone https://github.com/smorinlabs/template-press-rs.git
cd template-press-rs
make bootstrap    # install rustup and just if needed
just setup        # install the pinned tools and the Git hooks
just check-deps   # confirm that every tool is there
```

> [!TIP]
> You can also open the repository in VS Code or GitHub Codespaces with the
> `.devcontainer/devcontainer.json` environment (`R44`), which runs these steps for you.

## 3. Run the checks

```bash
just check
```

`just check` runs all nine read-only gates in parallel (`format-check`,
`check-files`, `security`, `check-hygiene`, `check-shell`, `lint`, `typecheck`,
`test`, and `deny`).

Check the documentation too:

```bash
just docs-build
just docs-check
just docs-api
```

## 4. Check the library

```bash
just lib-check
```

This packs `template-press-core` and `template-press`, and builds small programs against the packed files, with
and without default features. See the [Library Reference](../reference/library-reference.md).

## 5. Try `press`

This repository is a template too, so `press` can check it:

```bash
cargo run --bin press -- --version
cargo run --bin press -- check-tools --target .
cargo run --bin press -- verify
```

See the [CLI Reference](../reference/cli-reference.md) for every command and option.

## 6. Next steps

- [Development Workflow](../tasks/development-workflow.md) covers daily work.
- [Rules Reference](../reference/rules-reference.md) explains `press/press-rules.toml`.
- [Bootstrap Skill Guide](../skills/new-rust-project.md) covers creating a new project from this repository.
