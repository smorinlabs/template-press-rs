# template-press-cli (`press`)

Turn any working repository into a template. This crate is the `press` program, built on the
[`template-press`](https://crates.io/crates/template-press) library.

## Installation

```sh
cargo install template-press-cli --locked
```

## Usage

```sh
press rebrand --target ./my-app --config press-answers.toml --dry-run
press verify
press --help
```

The [Template Press README](https://github.com/smorinlabs/template-press-rs#readme) explains how to make and
use a template, and how to install `press` without Rust.

## License

Dual-licensed under [Apache-2.0](LICENSE) or [MIT](LICENSE-MIT), at your option.
