//! CLI-crate contract tests for the `clap` grammar, color precedence, and exit codes
//! (`R60`, `R65`, `R67`).

use std::process::ExitCode;

use anstream::ColorChoice;
use clap::CommandFactory;
use template_press_cli::{
    CURATED_ENV_VARS, Cli, ColorArg, EnvLookup, Exit, MapEnv, ProcessEnv, render_version_line,
    resolve_color, resolve_stream_color,
};

#[test]
fn r60_clap_grammar_invariants_curated_env_depth_and_hidden_aliases() {
    let cmd = Cli::command();
    // R60 AC1: clap debug_assert validates flag/short/subcommand consistency.
    cmd.clone().debug_assert();

    // R60 AC5: every clap `env = ...` binding matches CURATED_ENV_VARS exactly.
    let mut found_envs: Vec<(String, String)> = Vec::new();
    for arg in cmd.get_arguments() {
        if let Some(env_name) = arg.get_env() {
            found_envs.push((
                arg.get_id().as_str().to_owned(),
                env_name.to_string_lossy().into_owned(),
            ));
        }
    }
    found_envs.sort();
    let mut expected_envs: Vec<(String, String)> = CURATED_ENV_VARS
        .iter()
        .map(|(id, env)| ((*id).to_owned(), (*env).to_owned()))
        .collect();
    expected_envs.sort();
    assert_eq!(found_envs, expected_envs, "R60 AC5 curated env var drift");

    // R60 AC8 (max depth <= 3), AC10 (hidden aliases only).
    fn check_tree(c: &clap::Command, depth: usize) {
        assert!(
            depth <= 3,
            "command `{}` exceeds max depth 3 (R60 AC8)",
            c.get_name()
        );
        let visible_aliases: Vec<&str> = c.get_visible_aliases().collect();
        assert!(
            visible_aliases.is_empty(),
            "command `{}` must not declare visible aliases (R60 AC10): {visible_aliases:?}",
            c.get_name()
        );
        for sub in c.get_subcommands() {
            if sub.get_name() != "help" {
                check_tree(sub, depth + 1);
            }
        }
    }
    check_tree(&cmd, 1);

    assert_eq!(
        render_version_line(),
        format!("press {}\n", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn r65_color_precedence_ladder_and_stream_independence() {
    let empty = MapEnv::default();
    let xterm = MapEnv::from_pairs([("TERM", "xterm-256color")]);
    assert_eq!(resolve_color(None, &empty), ColorChoice::Auto);
    assert!(resolve_stream_color(ColorChoice::Auto, true, &xterm));
    assert!(!resolve_stream_color(ColorChoice::Auto, false, &xterm));

    // The flag beats the environment, and `auto` defers to it.
    let no_color = MapEnv::from_pairs([("NO_COLOR", "1")]);
    let force_color = MapEnv::from_pairs([("FORCE_COLOR", "1")]);
    assert_eq!(
        resolve_color(Some(ColorArg::Always), &no_color),
        ColorChoice::Always
    );
    assert_eq!(
        resolve_color(Some(ColorArg::Never), &force_color),
        ColorChoice::Never
    );
    assert_eq!(
        resolve_color(Some(ColorArg::Auto), &no_color),
        ColorChoice::Never
    );

    // NO_COLOR=1 beats FORCE_COLOR=1; empty NO_COLOR="" is unset.
    let both = MapEnv::from_pairs([("NO_COLOR", "1"), ("FORCE_COLOR", "1")]);
    assert_eq!(resolve_color(None, &both), ColorChoice::Never);
    let empty_nc_force = MapEnv::from_pairs([("NO_COLOR", ""), ("FORCE_COLOR", "1")]);
    assert_eq!(resolve_color(None, &empty_nc_force), ColorChoice::Always);

    // CLICOLOR=0 disables, CLICOLOR=1 enables on TTY, CLICOLOR_FORCE=1 enables.
    let clicolor_zero = MapEnv::from_pairs([("CLICOLOR", "0"), ("TERM", "xterm-256color")]);
    assert!(!resolve_stream_color(
        ColorChoice::Auto,
        true,
        &clicolor_zero
    ));
    let clicolor_one = MapEnv::from_pairs([("CLICOLOR", "1")]);
    assert!(resolve_stream_color(ColorChoice::Auto, true, &clicolor_one));
    let clicolor_force = MapEnv::from_pairs([("CLICOLOR_FORCE", "1")]);
    assert!(resolve_stream_color(
        ColorChoice::Auto,
        false,
        &clicolor_force
    ));

    // Tier 5: TERM=dumb suppresses Auto even on a TTY, but Always overrides it.
    let dumb = MapEnv::from_pairs([("TERM", "dumb")]);
    assert!(!resolve_stream_color(ColorChoice::Auto, true, &dumb));
    assert!(resolve_stream_color(ColorChoice::Always, false, &dumb));
    assert!(!resolve_stream_color(ColorChoice::Never, true, &xterm));

    let built = MapEnv::new()
        .with("PRESS_B", "2")
        .with("PRESS_A", "1")
        .with("OTHER", "3");
    assert_eq!(
        built.iter_prefixed("PRESS_"),
        vec![
            ("PRESS_A".to_owned(), "1".to_owned()),
            ("PRESS_B".to_owned(), "2".to_owned()),
        ]
    );
    let _ = ProcessEnv.iter_prefixed("");
}

#[test]
fn exit_codes_match_cli_design_standard_r6_1() {
    for (exit, code) in [
        (Exit::Success, 0),
        (Exit::Runtime, 1),
        (Exit::Usage, 2),
        (Exit::SigInt, 130),
        (Exit::SigTerm, 143),
    ] {
        assert_eq!(exit.code(), code);
        assert_eq!(ExitCode::from(exit), ExitCode::from(code));
    }
}

#[test]
fn press_binary_reports_version() {
    let bin = env!("CARGO_BIN_EXE_press");
    let output = std::process::Command::new(bin)
        .arg("--version")
        .output()
        .expect("press --version must execute");
    assert!(
        output.status.success(),
        "press --version exited with {:?}",
        output.status
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.trim(),
        format!("press {}", template_press::VERSION),
        "press --version must print `press <VERSION>`"
    );
}
