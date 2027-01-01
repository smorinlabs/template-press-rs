# Workspace Architecture

Template Press is three crates. Each depends only on the one below it:

```text
template-press-cli    the `press` program: options, output, logs, exit codes
        |
        v
template-press        the public library: re-exports the engine
        |
        v
template-press-core   the rename engine
```

- **`crates/core` (`template-press-core`)** does the work: it reads the rules, plans the changes, rewrites and
  renames files, runs declared commands, and searches for leftover names. It never prints or exits.
- **`src/` (`template-press`)** is the library that other Rust programs depend on. It has no code of its own
  beyond its version and a private test helper.
- **`crates/cli` (`template-press-cli`)** reads the command line, prints results, sets up logging, and chooses
  the exit code.

A program that uses the library therefore doesn't download command-line packages such as `clap`.
[ADR 0001](../adr/0001-library-first-workspace-topology.md) records that decision.

## How a press runs

1. **Read.** Load the rules, the current names, and the new names. Compare the current names with the project
   files and Git's `origin`.
2. **Plan.** List every replacement, rename, and declared step. Everything that can be refused is refused here,
   before any file changes. `--dry-run` stops after this step.
3. **Apply.** Rewrite and reset files, rename paths, remove files, and run `[[edit]]` and `[[regenerate]]`
   commands.
4. **Check.** Search the result for old names. Only a clean result gets a receipt.

`press verify` does the same in a temporary copy, with made-up new names and without running commands.

## How the boundaries are enforced

- **`deny.toml`** stops packages such as `clap`, `anyhow`, and `tracing-subscriber` from entering the library
  crates, and bans `tokio` and `axum` everywhere.
- **`clippy.toml`** files ban calls such as `std::process::exit` in the library crates.
- **Compiler lints** require documentation on public items and forbid unsafe code.
- **`tests/workspace_edges.rs`** checks the crate graph, allowed dependencies, and source boundaries.
- **`just lib-check`** builds small programs against the packed libraries.
