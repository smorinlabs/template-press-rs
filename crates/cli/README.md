# template-press-cli (`press`)

Command-line interface (`press`) for `template-press`, built on top of the standalone
[`template-press`](https://crates.io/crates/template-press) library crate.

## Installation

```sh
cargo install template-press-cli --locked
```

Disable desktop clipboard support (`arboard`) on headless systems:

```sh
cargo install template-press-cli --locked --no-default-features
```

## Usage

```sh
press --help
press --version
press diagnostics --json
press config show
press project list --output json
```

## Feature flags

| Feature     | Default | Description                                                       |
| ----------- | ------- | ----------------------------------------------------------------- |
| `clipboard` | yes     | Enables `--copy` OS clipboard support via `arboard`.              |
| `keychain`  | no      | Enables native OS keychain storage via `template-press/keychain`. |

## License

Dual-licensed under [Apache-2.0](LICENSE) or [MIT](LICENSE-MIT), at your option.
