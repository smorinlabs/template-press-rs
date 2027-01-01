# template-press-core

The rename engine behind [Template Press](https://github.com/smorinlabs/template-press-rs), which turns any
working repository into a template.

Use the [`template-press`](https://crates.io/crates/template-press) crate instead of this one. It exports the
same API, and its documentation is the place to start. To install the `press` program, use
[`template-press-cli`](https://crates.io/crates/template-press-cli).

## Feature flags

| Feature  | Default | Description                                                   |
| -------- | ------- | ------------------------------------------------------------- |
| `config` | yes     | The rename engine, and the TOML and JSON files that it reads. |

## Usage

```rust
use template_press_core::replace_token;

let renamed = replace_token("import demo_widget", "package_name", "demo_widget", "acme")?;
assert_eq!(renamed, "import acme");
# Ok::<(), template_press_core::ValidationError>(())
```

## License

Dual-licensed under [Apache-2.0](LICENSE) or [MIT](LICENSE-MIT), at your option.
