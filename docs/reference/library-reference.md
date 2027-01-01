# Library Reference (`template-press`)

`template-press` is the Rust library behind `press`. It has no command-line, async, or HTTP dependencies, and
it never prints, exits the process, or installs a log subscriber. The `press` program is a separate crate,
`template-press-cli`.

```bash
cargo add template-press
```

## Features

| Feature  | Default | What it adds                                             |
| -------- | ------- | -------------------------------------------------------- |
| `config` | yes     | The rename engine, and the TOML and JSON files it reads. |

Without `config`, only the identity, name-matching, and filesystem safety code is built:

```bash
cargo add template-press --no-default-features
```

## Examples

Replace a name in text. Only whole names are replaced:

```rust
use template_press::replace_token;

let renamed = replace_token("import demo_widget", "package_name", "demo_widget", "acme")?;
assert_eq!(renamed, "import acme");

let kept = replace_token("demo_widgets", "package_name", "demo_widget", "acme")?;
assert_eq!(kept, "demo_widgets");
# Ok::<(), template_press::ValidationError>(())
```

Read a template's rules (needs `config`):

```rust
use std::path::Path;
use template_press::load_rules;

let rules = load_rules(Path::new("./my-template"))?;
println!("{} protected names", rules.keep_names.len());
# Ok::<(), Box<dyn std::error::Error>>(())
```

The full API is on [docs.rs](https://docs.rs/template-press).

## What you can rely on

- **Public API:** every module is private, and the public items are re-exported from the crate root. The
  build fails on a public item that has no documentation or cannot be reached.
- **No unsafe code:** `unsafe_code = "forbid"` applies to the whole workspace.
- **Errors:** functions return typed errors, such as `ValidationError` and `PressConfigError`.
- **Logs:** the library emits `tracing` events. They go nowhere until your program installs a subscriber.
- **Checks:** `cargo-semver-checks` guards the public API of both library crates. `just lib-check` packs them
  and builds small programs against the packed files.
