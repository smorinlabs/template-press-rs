//! Generative property-based tests at the identity config and renaming seams (`R33` F122).

use std::fs;

use proptest::prelude::*;
use tempfile::TempDir;
use template_press::{Identity, load_source_config, render_source_config, replace_token};

proptest! {
    #[test]
    fn source_config_round_trip_preserves_every_value(
        package in "[a-z]{3,8}_[a-z]{3,8}",
        owner in "[a-z]{3,12}",
        author in "[A-Za-z][A-Za-z '\"\\\\é]{0,20}[A-Za-z]",
        display in prop::option::of("[A-Z][a-z]{2,8} [A-Z][a-z]{2,8}"),
    ) {
        let identity = Identity {
            repo_name: package.replace('_', "-"),
            app_name: package.replace('_', ""),
            email: format!("{owner}@example.com"),
            package_name: package,
            owner,
            author,
            display_name: display,
            npm_name: None,
            cli_name: None,
            cargo_names: std::collections::BTreeMap::new(),
        };
        prop_assume!(identity.validate().is_ok());
        let tmp = TempDir::new().expect("temp dir");
        fs::create_dir(tmp.path().join("press")).expect("mkdir");
        fs::write(
            tmp.path().join("press/press-source.toml"),
            render_source_config(&identity),
        )
        .expect("write");
        let loaded = load_source_config(tmp.path(), None).expect("load");
        prop_assert_eq!(loaded, Some(identity));
    }

    #[test]
    fn replacing_a_name_is_reversible(
        before in "[ -/:-@]{0,12}",
        after in "[ -/:-@]{0,12}",
        old in "old_[a-z]{3,8}",
        new in "new_[a-z]{3,8}",
    ) {
        let text = format!("{before}{old}{after}");
        let renamed = replace_token(&text, "package_name", &old, &new).expect("replace");
        prop_assert!(!renamed.contains(&old));
        prop_assert_eq!(replace_token(&renamed, "package_name", &new, &old).expect("replace"), text);
    }
}
