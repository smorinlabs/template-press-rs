# template-press-rs-cli (`tpress`)

Command-line interface (`tpress`) for `template-press-rs`, built on top of the standalone
[`template-press-rs`](https://crates.io/crates/template-press-rs) library crate.

## Installation

```sh
cargo install template-press-rs-cli --locked
```

Disable desktop clipboard support (`arboard`) on headless systems:

```sh
cargo install template-press-rs-cli --locked --no-default-features
```

## Usage

```sh
tpress --help
tpress --version
tpress diagnostics --json
tpress config show
tpress project list --output json
```

## Feature flags

| Feature     | Default | Description                                                          |
| ----------- | ------- | -------------------------------------------------------------------- |
| `clipboard` | yes     | Enables `--copy` OS clipboard support via `arboard`.                 |
| `keychain`  | no      | Enables native OS keychain storage via `template-press-rs/keychain`. |

## License

Dual-licensed under [Apache-2.0](LICENSE) or [MIT](LICENSE-MIT), at your option.
