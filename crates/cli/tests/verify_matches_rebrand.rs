//! `press verify` and `press rebrand` must agree about the same template (P04).

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use tempfile::TempDir;
use template_press::{git_hardening_args, resolve_target_path, scrubbed_git_env};
use template_press_cli::{CliRuntime, Exit, MapEnv, execute_cli};

const RECEIPT: &str = "press/press-receipt.toml";
const RULES: &str = "press/press-rules.toml";

struct Out {
    exit: Exit,
    stdout: String,
    stderr: String,
}

impl Out {
    fn all(&self) -> String {
        format!("{:?}\n{}\n{}", self.exit, self.stdout, self.stderr)
    }
}

fn press(args: &[&str]) -> Out {
    let env = MapEnv::default();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let mut rt = CliRuntime {
        env: &env,
        cwd: std::env::temp_dir(),
        stderr_is_tty: false,
        stdout: &mut stdout,
        stderr: &mut stderr,
    };
    let argv: Vec<OsString> = std::iter::once(&"press")
        .chain(args)
        .map(OsString::from)
        .collect();
    let exit = execute_cli(&mut rt, &argv).expect("press runs");
    Out {
        exit,
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .env_clear()
        .envs(scrubbed_git_env(None, None))
        .args(git_hardening_args())
        .args(args)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// `[identity]` or `[answers]` values, in file order.
type Names<'a> = [(&'a str, &'a str)];

/// A small template in its own folder, next to the answers file.
struct Template {
    _dir: TempDir,
    repo: PathBuf,
}

impl Template {
    fn new(repo_url: &str, identity: &Names<'_>, files: &[(&str, &[u8])]) -> Self {
        let dir = TempDir::new().expect("tempdir");
        let repo = resolve_target_path(Path::new("."), dir.path()).join("repo");
        fs::create_dir_all(repo.join("press")).expect("press dir");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Test"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["remote", "add", "origin", repo_url]);
        let template = Self { _dir: dir, repo };
        template.write("press/press-source.toml", names("identity", identity));
        for (path, bytes) in files {
            template.write(path, bytes);
        }
        template
    }

    /// A Python template whose names are all spelled `acme-widget` or `acmectl`.
    fn python(files: &[(&str, &[u8])]) -> Self {
        let template = Self::new(
            "https://github.com/acme-labs/acme-widget.git",
            &[
                ("package_name", "acme_widget"),
                ("repo_name", "acme-widget"),
                ("app_name", "acmectl"),
                ("author", "Ann Smith"),
                ("email", "ann@example.com"),
                ("owner", "acme-labs"),
            ],
            files,
        );
        template.write(
            "pyproject.toml",
            "[project]\nname = \"acme-widget\"\n\
             authors = [{ name = \"Ann Smith\", email = \"ann@example.com\" }]\n\n\
             [project.scripts]\nacmectl = \"acme_widget.cli:main\"\n",
        );
        template.write("src/acme_widget/__init__.py", "NAME = 'acme-widget'\n");
        template
    }

    /// A Node template that declares `cli_name`, like `ts-launch-blueprint`.
    fn node(files: &[(&str, &[u8])]) -> Self {
        let template = Self::new(
            "https://github.com/acme-labs/acme-widget.git",
            &[
                ("package_name", "acme_widget"),
                ("repo_name", "acme-widget"),
                ("app_name", "acme_ctl"),
                ("cli_name", "acme-ctl"),
                ("author", "Ann Smith"),
                ("email", "ann@example.com"),
                ("owner", "acme-labs"),
            ],
            files,
        );
        template.write(
            "package.json",
            "{\n  \"name\": \"acme-widget\",\n  \"author\": \"Ann Smith <ann@example.com>\",\n  \
             \"bin\": { \"acme-ctl\": \"src/cli.js\" }\n}\n",
        );
        template.write(
            "src/cli.js",
            "import 'acme-widget-core';\nprocess.env.ACME_CTL_LOG_LEVEL; // acme_ctl acme-ctl\n",
        );
        template
    }

    fn write(&self, rel: &str, bytes: impl AsRef<[u8]>) {
        let path = self.repo.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, bytes).expect("write");
    }

    fn rules(self, text: &str) -> Self {
        self.write("press/press-rules.toml", text);
        self
    }

    fn commit(&self) {
        git(&self.repo, &["add", "-A", "-f"]);
        git(&self.repo, &["commit", "-q", "-m", "template"]);
    }

    fn verify(&self, extra: &[&str]) -> Out {
        let target = self.repo.to_string_lossy();
        press(&[&["verify", "--target", &target], extra].concat())
    }

    fn rebrand(&self, answers: &Names<'_>, extra: &[&str]) -> Out {
        let file = self.repo.with_file_name("answers.toml");
        fs::write(&file, names("answers", answers)).expect("answers");
        let (target, file) = (self.repo.to_string_lossy(), file.to_string_lossy());
        press(&[&["rebrand", "--target", &target, "--config", &file], extra].concat())
    }

    /// Run `press verify` in the new project, as its first CI run would.
    fn verify_as_new_project(&self, owner: &str, repo: &str) -> Out {
        let url = format!("https://github.com/{owner}/{repo}.git");
        git(&self.repo, &["remote", "set-url", "origin", &url]);
        git(&self.repo, &["add", "-A"]);
        git(&self.repo, &["commit", "-q", "-m", "pressed"]);
        self.verify(&[])
    }

    fn status(&self) -> String {
        git(&self.repo, &["status", "--porcelain"])
    }

    fn has_receipt(&self) -> bool {
        self.repo.join(RECEIPT).exists()
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.repo.join(rel)).expect("read")
    }
}

fn names(table: &str, values: &Names<'_>) -> String {
    let lines: Vec<String> = values
        .iter()
        .map(|(key, value)| format!("{key} = \"{value}\"\n"))
        .collect();
    format!("[{table}]\n{}", lines.concat())
}

const PEOPLE: [(&str, &str); 3] = [
    ("author", "Jane Dev"),
    ("email", "jane@example.com"),
    ("owner", "janedev"),
];

fn answers<'a>(package: &'a str, repo: &'a str, app: &'a str) -> Vec<(&'a str, &'a str)> {
    let mut out = vec![
        ("package_name", package),
        ("repo_name", repo),
        ("app_name", app),
    ];
    out.extend(PEOPLE);
    out
}

fn orbit() -> Vec<(&'static str, &'static str)> {
    answers("orbit_tools", "orbit-tools", "orbit")
}

#[test]
fn rebrand_refuses_a_receipt_while_old_names_remain() {
    // Each case is an old name that the rewriter cannot see.
    for (path, bytes) in [
        ("notes.txt", b"AcmeWidget acmewidget\n".as_slice()),
        ("logo.bin", b"\xff acme-widget".as_slice()),
        ("latin1.txt", b"\xe9 acme_widget\n".as_slice()),
        ("dist/out.txt", b"acme-widget\n".as_slice()),
        ("build/out.txt", b"acme-widget\n".as_slice()),
    ] {
        let template = Template::python(&[(path, bytes)]);
        template.commit();
        assert_eq!(template.verify(&[]).exit, Exit::Runtime, "{path}");

        let out = template.rebrand(&orbit(), &[]);
        assert_eq!(out.exit, Exit::Runtime, "{path}: {}", out.all());
        assert!(out.stderr.contains(path), "{path}: {}", out.all());
        assert!(!out.stderr.contains("__init__"), "{path}: {}", out.all());
        assert!(!out.stdout.contains("verified: no identity leftovers"));
        assert!(!template.has_receipt(), "{path}");
        assert!(out.stderr.contains("nothing written"), "{}", out.all());
        assert_eq!(template.status(), "", "{path}");
    }
}

#[test]
fn rebrand_refuses_an_unsupported_name_combination_before_writing() {
    // Only the repository name changes, which also changes the package name in pyproject.toml (#40).
    let template = Template::python(&[]);
    template.commit();
    let names = answers("acme_widget", "orbit-tools", "orbit");
    for extra in [["--dry-run"].as_slice(), &[]] {
        let out = template.rebrand(&names, extra);
        assert_eq!(out.exit, Exit::Runtime, "{extra:?}: {}", out.all());
        assert!(out.stderr.contains("nothing written"), "{}", out.all());
        assert!(out.stderr.contains("package_name"), "{}", out.all());
        assert!(!out.stderr.contains("PARTIALLY"), "{}", out.all());
        assert_eq!(template.status(), "");
    }
}

#[test]
fn rebrand_warns_when_a_command_may_fix_an_unsupported_combination() {
    let rules =
        format!("[[edit]]\nfile = \"pyproject.toml\"\ncommand = {PROGRAM}\nexpect = \"name\"\n");
    let template = Template::python(&[]).rules(&rules);
    template.commit();
    let names = answers("acme_widget", "orbit-tools", "orbit");
    let out = template.rebrand(&names, &["--dry-run"]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    let warning = "warning: a trial press in a private copy failed";
    assert!(out.stderr.contains(warning), "{}", out.all());
    assert!(out.stderr.contains("package_name"), "{}", out.all());
}

#[test]
fn rebrand_waits_for_the_command_before_it_judges_the_file_it_changes() {
    let rules = format!("[[edit]]\nfile = \"notes.txt\"\ncommand = {PROGRAM}\nexpect = \"Acme\"\n");
    let template = Template::python(&[("notes.txt", b"AcmeWidget\n")]).rules(&rules);
    template.commit();
    let dry_run = template.rebrand(&orbit(), &["--dry-run"]);
    assert_eq!(dry_run.exit, Exit::Success, "{}", dry_run.all());
    // This command fixes nothing, so the last check still stops the receipt.
    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
    assert!(out.stderr.contains("notes.txt"), "{}", out.all());
    assert!(out.stderr.contains("PARTIALLY rewritten"), "{}", out.all());
    assert!(!template.has_receipt());
}

#[test]
fn rebrand_waits_for_the_command_before_it_judges_the_folder_it_rebuilds() {
    // The file already holds a new name, which `press` cannot rewrite in a binary file.
    let rules = format!("[[regenerate]]\ndir = \"generated\"\ncommand = {PROGRAM}\n");
    let template = Template::python(&[("generated/out.bin", b"\xff orbit_tools")]).rules(&rules);
    template.commit();
    let out = template.rebrand(&orbit(), &["--dry-run"]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

#[test]
fn rebrand_refuses_equal_names_that_no_command_can_fix() {
    let rules = format!(
        "[verify]\nequal_fields = \"error\"\n\n\
         [[edit]]\nfile = \"pyproject.toml\"\ncommand = {PROGRAM}\nexpect = \"name\"\n"
    );
    let template = Template::python(&[]).rules(&rules);
    template.commit();
    let out = template.rebrand(&answers("zephyr", "zephyr", "zephyr"), &[]);
    assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
    assert!(out.stderr.contains("nothing written"), "{}", out.all());
    assert!(out.stderr.contains("equal_fields"), "{}", out.all());
    assert_eq!(template.status(), "");
}

#[cfg(unix)]
#[test]
fn rebrand_allows_a_command_to_write_a_name_that_is_nowhere_else() {
    let template = Template::node(&[
        ("names.txt", b"pending\n"),
        ("names.sh", b"printf 'app: or%s\\n' bit > names.txt\n"),
    ])
    .rules(
        "[[edit]]\nfile = \"names.txt\"\ncommand = [\"sh\", \"names.sh\"]\nexpect = \"app: \"\n",
    );
    template.write("src/cli.js", "// program\n");
    template.commit();
    let mut names = answers("zephyr", "zephyr", "orbit");
    names.push(("cli_name", "zephyr"));
    let out = template.rebrand(&names, &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    assert!(template.has_receipt());
}

#[test]
fn verify_warns_when_rebrand_would_refuse_the_folder() {
    let template = Template::python(&[(".gitignore", b"*.tmp\n")]);
    template.commit();
    template.write("src/acme_widget/left.tmp", "x");
    let rebrand = template.rebrand(&orbit(), &["--dry-run"]);
    assert_eq!(rebrand.exit, Exit::Usage, "{}", rebrand.all());
    let out = template.verify(&[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    let warning = "warning: press rebrand would refuse this folder, whatever the new names are:";
    assert!(out.stderr.contains(warning), "{}", out.all());
    assert!(out.stderr.contains("left.tmp"), "{}", out.all());
    assert!(!out.stderr.contains("of this shape"), "{}", out.all());
}

#[test]
fn verify_warns_about_name_shapes_that_rebrand_refuses() {
    let plain = Template::python(&[]);
    plain.commit();
    let out = plain.verify(&["--json"]);
    let data: serde_json::Value = serde_json::from_str(&out.stdout).expect("json");
    assert_eq!(
        data["name_shapes"],
        serde_json::json!([
            { "shape": "one word", "supported": true },
            { "shape": "unrelated", "supported": true },
        ]),
        "{}",
        out.all()
    );

    // An npm name that equals the command name makes `name-core` ambiguous.
    let template = Template::node(&[]);
    let source = template.read("press/press-source.toml");
    let source = format!("{source}npm_name = \"acme-js\"\n");
    template.write("press/press-source.toml", source);
    let manifest = template.read("package.json");
    let manifest = manifest.replace("\"acme-widget\"", "\"acme-js\"");
    template.write("package.json", manifest);
    template.commit();
    let out = template.verify(&[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    assert!(
        out.stderr
            .contains("warning: press rebrand refuses new names of this shape: one word"),
        "{}",
        out.all()
    );
    assert_eq!(template.status(), "");
}

#[test]
fn rebrand_honors_every_way_to_accept_an_old_name() {
    let template = Template::python(&[
        ("kept.txt", b"uses acme-widget-action\n"),
        ("skipped/a.bin", b"\xff acme-widget"),
        ("vendor/v.txt", b"first line\nupstream Acme.Widget\n"),
    ])
    .rules(
        "[rules]\nkeep_names = [\"acme-widget-action\"]\nverify_ignore = [\"skipped\"]\n\
         extra_exclude_dirs = [\"vendor\"]\n\n\
         [[verify.ignore]]\nfield = \"repo_name\"\nfile = \"vendor/v.txt\"\nanchor = \"upstream\"\n\n\
         [[verify.ignore]]\nfield = \"package_name\"\nfile = \"vendor/v.txt\"\nanchor = \"upstream\"\n",
    );
    template.commit();
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
    let out = template.rebrand(&orbit(), &["--keep-press"]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    let after = template.verify_as_new_project("janedev", "orbit-tools");
    assert_eq!(after.exit, Exit::Success, "{}", after.all());
}

#[test]
fn rebrand_accepts_new_names_that_contain_or_reuse_the_old_ones() {
    // The old name is part of the new email address, equal to the new owner, or unchanged.
    for (field, value) in [
        ("email", "jane@acmewidget.example.com"),
        ("owner", "acmewidget"),
        ("author", "Acme Widget Team"),
        ("app_name", "acmectl"),
    ] {
        let mut names = orbit();
        for name in &mut names {
            if name.0 == field {
                name.1 = value;
            }
        }
        let template = Template::python(&[(
            "README.md",
            b"# acme-widget\nRun acmectl, by Ann Smith (ann@example.com) of acme-labs\n",
        )]);
        template.commit();
        let out = template.rebrand(&names, &[]);
        assert_eq!(out.exit, Exit::Success, "{field}: {}", out.all());
        assert!(template.read("README.md").contains(value), "{field}");
        assert!(template.has_receipt());
    }
}

#[test]
fn related_command_names_can_be_pressed_and_then_verified() {
    for (package, repo, app, cli) in [
        ("zephyr", "zephyr", "zephyr", "zephyr"),
        ("orbit_tools", "orbit-tools", "orbit", "orbit"),
        ("orbit_tools", "orbit-tools", "orbit_tools", "orbit-tools"),
    ] {
        let template = Template::node(&[]);
        template.commit();
        let mut names = answers(package, repo, app);
        names.push(("cli_name", cli));
        let out = template.rebrand(&names, &[]);
        assert_eq!(out.exit, Exit::Success, "{repo}/{cli}: {}", out.all());
        assert!(
            template
                .read("src/cli.js")
                .contains(&format!("{repo}-core"))
        );

        let after = template.verify_as_new_project("janedev", repo);
        assert_eq!(after.exit, Exit::Success, "{repo}/{cli}: {}", after.all());
    }
}

#[test]
fn a_late_refusal_does_not_claim_that_nothing_was_written() {
    // `zephyr-core` could be another npm package, so the new project cannot pass `press verify`.
    let rules =
        format!("[[edit]]\nfile = \"src/cli.js\"\ncommand = {PROGRAM}\nexpect = \"import\"\n");
    let template = Template::node(&[]).rules(&rules);
    let source = template.read("press/press-source.toml");
    let source = format!("{source}npm_name = \"acme-js\"\n");
    template.write("press/press-source.toml", source);
    let manifest = template.read("package.json");
    template.write(
        "package.json",
        manifest.replace("\"acme-widget\"", "\"acme-js\""),
    );
    template.commit();
    assert_eq!(template.verify(&[]).exit, Exit::Success);
    let mut names = answers("zephyr", "zephyr", "zephyr");
    names.extend([("cli_name", "zephyr"), ("npm_name", "zephyr")]);
    let out = template.rebrand(&names, &[]);
    assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
    assert!(out.stderr.contains("zephyr-core"), "{}", out.all());
    assert!(out.stderr.contains("PARTIALLY rewritten"), "{}", out.all());
    assert!(!out.stderr.to_lowercase().contains("nothing written"));
}

#[test]
fn rebrand_finds_old_names_in_a_renamed_file_that_git_ignores() {
    let template = Template::python(&[
        ("acme_widget.bin", b"\xff acme-widget"),
        (".gitignore", b"*.bin\n"),
    ]);
    template.commit();
    assert_eq!(template.verify(&[]).exit, Exit::Runtime);
    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
    assert!(out.stderr.contains("orbit_tools.bin"), "{}", out.all());
    assert!(!template.has_receipt());
}

#[test]
fn rebrand_accepts_an_exact_old_name_that_verify_ignore_lists() {
    let template = Template::python(&[("vendor/v.txt", b"first line\nupstream acme-widget\n")])
        .rules(
            "[rules]\nextra_exclude_dirs = [\"vendor\"]\n\n\
             [[verify.ignore]]\nfield = \"repo_name\"\nfile = \"vendor/v.txt\"\nanchor = \"upstream\"\n\n\
             [[verify.ignore]]\nfield = \"package_name\"\nfile = \"vendor/v.txt\"\nanchor = \"upstream\"\n",
        );
    template.commit();
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

#[test]
fn accepting_one_replaced_text_does_not_accept_another() {
    let vendor = b"allowedacme_ctltail\nblock\nacme_ctltail\n";
    let template = Template::node(&[("vendor/v.txt", vendor)]).rules(
        "[rules]\nextra_exclude_dirs = [\"vendor\"]\n\n\
         [[replace]]\npattern = \"allowed{app_name}tail\"\nreason = \"test\"\ncontent = true\n\n\
         [[replace]]\npattern = \"block\\n{app_name}tail\"\nreason = \"test\"\ncontent = true\n\n\
         [[verify.ignore]]\nfield = \"replace_rule\"\nfile = \"vendor/v.txt\"\nanchor = \"allowed\"\n",
    );
    template.commit();
    let mut names = orbit();
    names.push(("cli_name", "orbit"));
    let out = template.rebrand(&names, &[]);
    assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
    assert!(out.stderr.contains("vendor/v.txt"), "{}", out.all());
    assert!(!template.has_receipt());
}

#[test]
fn a_replaced_text_is_accepted_only_where_its_rule_writes() {
    let template = Template::python(&[
        ("docs/a.md", b"AcmeWidget Ann Smith\n"),
        ("logo.bin", b"\xff\xfeAcmeWidget Jane Dev"),
    ])
    .rules(
        "[[replace]]\npattern = \"AcmeWidget {author}\"\nreason = \"test\"\nfiles = [\"docs/*.md\"]\ncontent = true\n",
    );
    template.commit();
    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
    assert!(out.stderr.contains("logo.bin"), "{}", out.all());
    assert!(!out.stderr.contains("docs/a.md"), "{}", out.all());
}

#[cfg(unix)]
#[test]
fn a_replaced_text_is_accepted_only_in_links_that_its_rule_covers() {
    for (scope, link) in [
        ("files = [\"docs/**\"]\n", "absent/AcmeWidget Jane Dev"),
        ("", "/absent/AcmeWidget Jane Dev"),
        ("", "../AcmeWidget Jane Dev"),
    ] {
        let rules = format!(
            "[[replace]]\npattern = \"AcmeWidget {{author}}\"\nreason = \"test\"\n\
             {scope}paths = true\n"
        );
        let template = Template::python(&[("docs/a.md", b"plain\n")]).rules(&rules);
        std::os::unix::fs::symlink(link, template.repo.join("link")).expect("symlink");
        template.commit();
        let out = template.rebrand(&orbit(), &[]);
        assert_eq!(out.exit, Exit::Runtime, "{link}: {}", out.all());
        assert!(out.stderr.contains("old names remain"), "{}", out.all());
        assert!(!template.has_receipt());
    }
}

#[cfg(unix)]
#[test]
fn a_link_to_a_file_with_a_related_name_can_be_pressed() {
    let template = Template::node(&[("src/acme-widget-core.js", b"// core\n")]);
    std::os::unix::fs::symlink("src/acme-widget-core.js", template.repo.join("core.js"))
        .expect("symlink");
    template.commit();
    let mut names = answers("zephyr", "zephyr", "zephyr");
    names.push(("cli_name", "zephyr"));
    let out = template.rebrand(&names, &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    let after = template.verify_as_new_project("janedev", "zephyr");
    assert_eq!(after.exit, Exit::Success, "{}", after.all());
}

#[test]
fn scoped_npm_names_can_be_pressed() {
    let mut word = answers("zephyr", "zephyr", "zephyr");
    word.push(("cli_name", "zephyr"));
    let mut scoped = answers("orbit_tools", "orbit-tools", "orbit");
    scoped.extend([("cli_name", "orbit"), ("npm_name", "@orbit/acmewidget")]);
    for (names, repo, npm) in [(word, "zephyr", false), (scoped, "orbit-tools", true)] {
        let template = Template::node(&[("src/use.js", b"import '@acme-labs/acme-widget';\n")]);
        if npm {
            let source = template.read("press/press-source.toml");
            let source = format!("{source}npm_name = \"@acme-labs/acme-js\"\n");
            template.write("press/press-source.toml", source);
            let manifest = template.read("package.json");
            let manifest = manifest.replace("\"acme-widget\"", "\"@acme-labs/acme-js\"");
            template.write("package.json", manifest);
        }
        template.commit();
        let verify = template.verify(&[]);
        assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
        let out = template.rebrand(&names, &[]);
        assert_eq!(out.exit, Exit::Success, "{}", out.all());
        let after = template.verify_as_new_project("janedev", repo);
        assert_eq!(after.exit, Exit::Success, "{}", after.all());
    }
}

/// A command that exists on every machine that can build this project.
const PROGRAM: &str = "[\"cargo\", \"--version\"]";

#[test]
fn verify_refuses_each_rule_mistake_that_rebrand_refuses() {
    let edit = |file: &str, program: &str| {
        format!("[[edit]]\nfile = \"{file}\"\ncommand = {program}\nexpect = \"x\"\n")
    };
    let lock =
        "[rules]\nextra_exclude_files = [\"gen.txt\"]\n\n[[regenerate]]\nfile = \"gen.txt\"\n";
    for (case, rules, expected) in [
        (
            "excluded file without a rule",
            "[rules]\nextra_exclude_files = [\"gen.txt\"]\n".to_owned(),
            "excluded file gen.txt is neither regenerated",
        ),
        (
            "missing edit target",
            edit("absent.txt", PROGRAM),
            "edit target absent.txt: not git-tracked",
        ),
        (
            "edit script that does not exist",
            edit("gen.txt", "[\"scripts/absent.sh\"]"),
            "executable 'scripts/absent.sh' not found",
        ),
        (
            "edit command that names a renamed path",
            edit("gen.txt", "[\"cargo\", \"src/acme_widget/__init__.py\"]"),
            "name path(s) this press renames",
        ),
        (
            "missing regenerate output",
            format!("[[regenerate]]\nfile = \"uv.lock\"\ncommand = {PROGRAM}\n"),
            "regenerate output uv.lock: not git-tracked",
        ),
        (
            "missing reset target",
            "[rules]\nextra_exclude_files = [\"absent.txt\"]\n\n[[reset]]\nfile = \"absent.txt\"\n\
             stub = \"new\"\n"
                .to_owned(),
            "reset absent.txt: not git-tracked",
        ),
        (
            "reset that changes what Git ignores",
            "[rules]\nextra_exclude_files = [\".gitignore\"]\n\n[[reset]]\nfile = \".gitignore\"\n\
             stub = \"new\"\n"
                .to_owned(),
            "reset would change Git visibility input",
        ),
        (
            "regenerate command that names a removed path",
            format!(
                "{lock}command = [\"cargo\", \"notes.txt\"]\n\n[[remove]]\nfile = \"notes.txt\"\n\
                 reason = \"maintainers only\"\n"
            ),
            "notes.txt",
        ),
    ] {
        let template = Template::python(&[
            ("gen.txt", b"plain\n"),
            ("notes.txt", b"plain\n"),
            (".gitignore", b"*.tmp\n"),
        ])
        .rules(&rules);
        template.commit();
        let before = template.read("gen.txt");

        let rebrand = template.rebrand(&orbit(), &[]);
        assert_eq!(rebrand.exit, Exit::Usage, "{case}: {}", rebrand.all());
        assert!(
            rebrand.stderr.contains(expected),
            "{case}: {}",
            rebrand.all()
        );

        let verify = template.verify(&[]);
        assert_eq!(verify.exit, Exit::Usage, "{case}: {}", verify.all());
        assert!(verify.stderr.contains(expected), "{case}: {}", verify.all());
        assert_eq!(template.read("gen.txt"), before);

        let json = template.verify(&["--json"]);
        let data: serde_json::Value = serde_json::from_str(&json.stdout).expect(case);
        assert_eq!(data["verified"], false, "{case}");
        assert!(
            data["rule_problems"].to_string().contains(expected),
            "{case}: {data}"
        );
    }
}

#[test]
fn verify_allows_uncommitted_changes_to_files_that_rules_write() {
    let template = Template::python(&[
        ("gen.txt", b"plain\n"),
        ("edited.txt", b"plain\n"),
        ("CHANGES.txt", b"long history\n"),
        ("notes.txt", b"plain\n"),
        ("generated/a.txt", b"plain\n"),
        ("generated/b.txt", b"plain\n"),
    ])
    .rules(&format!(
        "[rules]\nextra_exclude_files = [\"gen.txt\", \"CHANGES.txt\"]\n\n\
         [[regenerate]]\nfile = \"gen.txt\"\ncommand = {PROGRAM}\n\n\
         [[regenerate]]\ndir = \"generated\"\ncommand = {PROGRAM}\n\n\
         [[edit]]\nfile = \"edited.txt\"\ncommand = {PROGRAM}\nexpect = \"x\"\n\n\
         [[reset]]\nfile = \"CHANGES.txt\"\nstub = \"new\"\n\n\
         [[remove]]\nfile = \"notes.txt\"\nreason = \"maintainers only\"\n"
    ));
    template.commit();
    for file in [
        "gen.txt",
        "edited.txt",
        "CHANGES.txt",
        "notes.txt",
        "generated/a.txt",
    ] {
        template.write(file, "edited\n");
    }
    template.write("generated/new.txt", "new\n");
    fs::remove_file(template.repo.join("generated/b.txt")).expect("remove");
    let out = template.verify(&[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());

    // The same files, not yet added to Git.
    git(&template.repo, &["rm", "-r", "-q", "--cached", "."]);
    let out = template.verify(&[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

#[test]
fn verify_names_everything_it_did_not_check() {
    let template = Template::python(&[
        ("gen.txt", b"plain\n"),
        ("uv.lock", b"plain\n"),
        ("edited.txt", b"plain\n"),
        ("assets/one.bin", b"\xff acme-widget"),
        ("assets/two.bin", b"\xff acme-widget"),
        (".gitignore", b".tools/\n"),
    ])
    .rules(
        "[rules]\nextra_exclude_files = [\"gen.txt\"]\nverify_ignore = [\"assets\", \"unused\"]\n\n\
         [[regenerate]]\nfile = \"gen.txt\"\ncommand = [\"cargo\", \"--version\"]\n\n\
         [[regenerate]]\nfile = \"uv.lock\"\ncommand = [\"press-test-absent\", \"lock\"]\n\n\
         [[edit]]\nfile = \"edited.txt\"\ncommand = [\".tools/bin/absent\"]\nexpect = \"x\"\n",
    );
    template.commit();
    let out = template.verify(&[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    for line in [
        "not verified (exempt): uv.lock",
        "not verified (command not run): edited.txt \u{2014} [[edit]] rule",
        "not verified (command not run): gen.txt \u{2014} [[regenerate]] rule",
        "not verified (verify_ignore): assets \u{2014} 2 files",
    ] {
        assert!(out.stdout.contains(line), "{line}: {}", out.all());
    }
    for program in ["press-test-absent", ".tools/bin/absent"] {
        let line = format!("program {program} is not installed here");
        assert!(out.stderr.contains(&line), "{line}: {}", out.all());
    }
    assert!(!out.stdout.contains("unused"), "{}", out.all());

    let quiet = template.verify(&["--quiet"]);
    assert_eq!(quiet.exit, Exit::Success, "{}", quiet.all());
    assert_eq!(quiet.stdout, "");
    for line in out.stdout.lines().filter(|l| l.starts_with("not ")) {
        assert!(quiet.stderr.contains(line), "{line}: {}", quiet.all());
    }

    let json = template.verify(&["--json"]);
    let data: serde_json::Value = serde_json::from_str(&json.stdout).expect("json");
    assert_eq!(data["verified"], true);
    assert_eq!(
        data["commands_not_run"],
        serde_json::json!([
            { "rule": "edit", "file": "edited.txt" },
            { "rule": "regenerate", "file": "gen.txt" },
            { "rule": "regenerate", "file": "uv.lock" },
        ])
    );
    assert_eq!(
        data["ignored_paths"],
        serde_json::json!([{ "name": "assets", "files": 2 }])
    );
    assert_eq!(
        data["missing_programs"],
        serde_json::json!([".tools/bin/absent", "press-test-absent"])
    );
}

#[test]
fn rebrand_names_the_files_that_its_last_check_skipped() {
    let line = "not verified (verify_ignore): assets \u{2014} 2 files";
    for quiet in [false, true] {
        let template = Template::python(&[
            ("assets/one.bin", b"\xff acme-widget"),
            ("src/acme_widget/assets/two.bin", b"\xff acme-widget"),
        ])
        .rules("[rules]\nverify_ignore = [\"assets\"]\n");
        template.commit();
        // Git ignores the file's new path, but the file is still part of the project.
        template.write(".gitignore", "*.bin\n");
        template.commit();
        let args: &[&str] = if quiet { &["--quiet"] } else { &[] };
        let out = template.rebrand(&orbit(), args);
        assert_eq!(out.exit, Exit::Success, "{}", out.all());
        let shown = if quiet { &out.stderr } else { &out.stdout };
        assert!(shown.contains(line), "{}", out.all());
    }
}

/// Press a template with longer names in every place that `press` rewrites. The tests below cover every
/// relation between the new names. Each case is a test of its own, because it runs `press` three times.
fn check_names_in_every_place(package: &str, repo: &str, app: &str, cli: &str) {
    let text = "acme-widget-core acme_widget_core @acme-labs/acme-widget @acme-labs/acme-widget-ui\n\
                acme-ctl acme_ctl ACME_CTL ACME_CTL_LOG_LEVEL acme-widget.config acme-widget/core\n\
                https://github.com/acme-labs/acme-widget/issues \"acme-ctl\" 'acme_ctl_x'\n";
    let template = Template::node(&[
        ("docs/all.md", text.as_bytes()),
        ("lib/acme-widget-core.js", b"// file\n"),
        ("packages/acme-widget-ui/index.js", b"// folder\n"),
        ("packages/@acme/acme-widget/index.js", b"// scoped folder\n"),
    ]);
    #[cfg(unix)]
    std::os::unix::fs::symlink("lib/acme-widget-core.js", template.repo.join("link.js"))
        .expect("symlink");
    template.commit();
    let case = format!("{package} {repo} {app} {cli}");
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{case}: {}", verify.all());
    let mut names = answers(package, repo, app);
    names.push(("cli_name", cli));
    let out = template.rebrand(&names, &[]);
    assert_eq!(out.exit, Exit::Success, "{case}: {}", out.all());
    let after = template.verify_as_new_project("janedev", repo);
    assert_eq!(after.exit, Exit::Success, "{case}: {}", after.all());
}

#[test]
fn one_new_name_works_in_every_place() {
    check_names_in_every_place("zephyr", "zephyr", "zephyr", "zephyr");
}

#[test]
fn a_short_command_name_works_in_every_place() {
    check_names_in_every_place("orbit_tools", "orbit-tools", "orbit", "orbit");
}

#[test]
fn an_app_name_equal_to_the_package_works_in_every_place() {
    check_names_in_every_place("orbit_tools", "orbit-tools", "orbit_tools", "orbit-tools");
}

#[test]
fn a_command_name_longer_than_the_package_works_in_every_place() {
    check_names_in_every_place("orbit", "orbit", "orbit_tools", "orbit-tools");
}

#[test]
fn a_command_name_equal_to_the_repository_works_in_every_place() {
    check_names_in_every_place("orbit_tools", "tools", "orbit", "tools");
}

#[test]
fn unrelated_names_work_in_every_place() {
    check_names_in_every_place("alpha_beta", "gamma-delta", "epsilon", "zeta");
}

#[test]
fn a_repository_name_that_contains_the_package_works_in_every_place() {
    check_names_in_every_place("orbit", "my-orbit", "orbit_cli", "orbit");
}

fn utf16(text: &str, unit: fn(u16) -> [u8; 2]) -> Vec<u8> {
    std::iter::once(0xfeff)
        .chain(text.encode_utf16())
        .flat_map(unit)
        .collect()
}

/// `press verify` finds a leftover in `file`, and `press rebrand` refuses before it writes.
fn assert_leftover(template: &Template, file: &str) {
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Runtime, "{file}: {}", verify.all());
    assert!(verify.stderr.contains(file), "{file}: {}", verify.all());
    let before = template.status();
    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Runtime, "{file}: {}", out.all());
    assert!(out.stderr.contains(file), "{file}: {}", out.all());
    assert!(
        out.stderr.contains("nothing written"),
        "{file}: {}",
        out.all()
    );
    assert_eq!(template.status(), before, "{file}");
}

#[test]
fn old_names_in_utf16_files_are_found() {
    for (file, text, unit) in [
        (
            "little.rc",
            "run acmectl\r\n",
            u16::to_le_bytes as fn(u16) -> [u8; 2],
        ),
        ("big.rc", "run acmectl\r\n", u16::to_be_bytes),
        ("author.rc", "by Ann Smith\r\n", u16::to_le_bytes),
    ] {
        let template = Template::python(&[(file, &utf16(text, unit))]);
        template.commit();
        assert_leftover(&template, file);
    }
}

#[test]
fn verify_ignore_reads_the_lines_of_utf16_files() {
    let template = Template::python(&[(
        "app.rc",
        &utf16("first\r\nRun acmectl\r\n", u16::to_le_bytes),
    )])
    .rules("[[verify.ignore]]\nfield = \"app_name\"\nfile = \"app.rc\"\nanchor = \"Run\"\n");
    template.commit();
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

#[test]
fn verify_finds_the_author_that_rebrand_refuses() {
    for text in ["by Ann Smith\n", "ann@example.com\n"] {
        let template = Template::python(&[("vendor/a.txt", text.as_bytes())])
            .rules("[rules]\nextra_exclude_dirs = [\"vendor\"]\n");
        template.commit();
        assert_leftover(&template, "vendor/a.txt");
    }
}

#[test]
fn an_accepted_author_passes_verify_and_rebrand() {
    let template = Template::python(&[("vendor/a.txt", b"by Ann Smith\n")]).rules(
        "[rules]\nextra_exclude_dirs = [\"vendor\"]\n\n[verify]\nextra_fields = [\"author\"]\n\n\
         [[verify.ignore]]\nfield = \"author\"\nfile = \"vendor/a.txt\"\n",
    );
    template.commit();
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

#[test]
fn files_that_rules_replace_may_name_the_author() {
    let template = Template::python(&[
        ("built.txt", b"Ann Smith\n"),
        ("generated/a.txt", b"Ann Smith\n"),
        ("log.txt", b"Ann Smith\n"),
        ("notes.txt", b"Ann Smith\n"),
    ])
    .rules(
        "[rules]\nextra_exclude_files = [\"built.txt\", \"log.txt\", \"notes.txt\"]\n\
         extra_exclude_dirs = [\"generated\"]\n\n\
         [[regenerate]]\nfile = \"built.txt\"\ncommand = [\"press-test-absent\"]\n\n\
         [[regenerate]]\ndir = \"generated\"\ncommand = [\"press-test-absent\"]\n\n\
         [[reset]]\nfile = \"log.txt\"\nstub = \"new\"\n\n\
         [[remove]]\nfile = \"notes.txt\"\nreason = \"maintainers only\"\n",
    );
    template.commit();
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
}

fn add_submodule(template: &Template, path: &str) {
    fs::create_dir_all(template.repo.join(path)).expect("mkdir");
    let entry = format!("160000,{},{path}", "1".repeat(40));
    git(
        &template.repo,
        &["update-index", "--add", "--cacheinfo", &entry],
    );
    git(&template.repo, &["commit", "-q", "-m", "submodule"]);
}

#[test]
fn a_template_with_a_submodule_passes_and_lists_it() {
    let template = Template::python(&[]);
    template.commit();
    add_submodule(&template, "vendor/sub");
    let line = "not verified (submodule): vendor/sub";
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
    assert!(verify.stdout.contains(line), "{}", verify.all());
    assert!(
        verify.stdout.contains("exemptions listed above"),
        "{}",
        verify.all()
    );
    let quiet = template.verify(&["--quiet"]);
    assert!(quiet.stderr.contains(line), "{}", quiet.all());
    let json = template.verify(&["--json"]);
    let data: serde_json::Value = serde_json::from_str(&json.stdout).expect("json");
    assert_eq!(data["verified"], true);
    assert_eq!(data["unavailable_submodules"][0], "vendor/sub");

    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

/// A private copy holds a made-up file in place of a submodule, which must not look like a name.
#[test]
fn a_template_named_like_press_can_have_a_submodule() {
    let template = Template::python(&[]);
    for file in ["press/press-source.toml", "pyproject.toml"] {
        template.write(file, template.read(file).replace("acmectl", "press"));
    }
    template.commit();
    add_submodule(&template, "vendor/sub");
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

#[test]
fn a_submodule_does_not_hide_an_old_name_elsewhere() {
    let template = Template::python(&[("a.bin", b"\xff acme-widget")]);
    template.commit();
    add_submodule(&template, "vendor/sub");
    assert_leftover(&template, "a.bin");
}

#[test]
fn verify_prints_one_json_object_on_every_exit() {
    let object = |out: &Out| -> serde_json::Value {
        serde_json::from_str(&out.stdout).unwrap_or_else(|err| panic!("{err}: {}", out.all()))
    };
    for (rules, expected) in [
        ("[rules]\ntypo = 1\n", "typo"),
        (
            "[[remove]]\nfile = \"absent\"\nreason = \"maintainers only\"\n",
            "absent",
        ),
        ("[[reset]]\nfile = \"absent\"\nstub = \"new\"\n", "absent"),
        (
            "[verify]\nextra_fields = [\"no_such_field\"]\n",
            "no_such_field",
        ),
    ] {
        let template = Template::python(&[]).rules(rules);
        template.commit();
        let out = template.verify(&["--json"]);
        assert_eq!(out.exit, Exit::Usage, "{rules}: {}", out.all());
        let data = object(&out);
        assert_eq!(data["verified"], false, "{rules}");
        assert!(data.to_string().contains(expected), "{rules}: {data}");
        assert!(out.stderr.contains(expected), "{rules}: {}", out.all());
    }

    let template = Template::python(&[]);
    fs::remove_file(template.repo.join("press/press-source.toml")).expect("remove");
    template.commit();
    let out = template.verify(&["--json"]);
    assert_eq!(out.exit, Exit::Usage, "{}", out.all());
    let error = object(&out)["error"]["message"].to_string();
    assert!(error.contains("no source-config"), "{error}");
    assert_eq!(template.verify(&[]).stdout, "");
}

/// A template with every kind of rule whose target changes in a press.
fn template_with_used_rules() -> Template {
    let template = Template::python(&[
        ("CHANGELOG.md", b"old\n"),
        ("press/stubs/log.md", b"new\n"),
        ("LOG.md", b"old\n"),
        ("notes.txt", b"plain\n"),
        ("internal/a.txt", b"plain\n"),
        ("internal/b/c.txt", b"plain\n"),
        ("edited.txt", b"x\n"),
    ])
    .rules(&format!(
        "[rules]\nextra_exclude_files = [\"CHANGELOG.md\", \"LOG.md\"]\n\n\
         [[reset]]\nfile = \"CHANGELOG.md\"\nstub = \"new\"\n\n\
         [[reset]]\nfile = \"LOG.md\"\nstub_file = \"press/stubs/log.md\"\n\n\
         [[remove]]\nfile = \"notes.txt\"\nreason = \"maintainers only\"\n\n\
         [[remove]]\ndir = \"internal\"\nreason = \"maintainers only\"\n\n\
         [[edit]]\nfile = \"edited.txt\"\ncommand = {PROGRAM}\nexpect = \"x\"\n"
    ));
    template.commit();
    template
}

#[test]
fn a_pressed_project_passes_with_working_rules() {
    let template = template_with_used_rules();
    let out = template.rebrand(&orbit(), &["--keep-press"]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    let after = template.verify_as_new_project("janedev", "orbit-tools");
    assert_eq!(after.exit, Exit::Success, "{}", after.all());
    assert!(!after.stdout.contains("already pressed"), "{}", after.all());
    let json = template.verify(&["--json"]);
    let data: serde_json::Value = serde_json::from_str(&json.stdout).expect("json");
    assert_eq!(data["rules_checked"], true);
}

#[test]
fn a_pressed_project_with_a_broken_rule_fails() {
    for file in ["CHANGELOG.md", "press/stubs/log.md", "edited.txt"] {
        let template = template_with_used_rules();
        let out = template.rebrand(&orbit(), &["--keep-press"]);
        assert_eq!(out.exit, Exit::Success, "{}", out.all());
        fs::remove_file(template.repo.join(file)).expect("remove");
        let after = template.verify_as_new_project("janedev", "orbit-tools");
        assert_eq!(after.exit, Exit::Usage, "{file}: {}", after.all());
        assert!(after.stderr.contains(file), "{file}: {}", after.all());
    }
}

/// Only a receipt excuses a file that a `[[remove]]` rule names, and a pressed project has one.
#[test]
fn a_project_can_be_pressed_twice() {
    let template = template_with_used_rules();
    let out = template.rebrand(&orbit(), &["--keep-press"]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    let after = template.verify_as_new_project("janedev", "orbit-tools");
    assert_eq!(after.exit, Exit::Success, "{}", after.all());
    let out = template.rebrand(
        &answers("comet_tools", "comet-tools", "cometctl"),
        &["--force", "--keep-press"],
    );
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    let after = template.verify_as_new_project("janedev", "comet-tools");
    assert_eq!(after.exit, Exit::Success, "{}", after.all());
}

#[cfg(unix)]
#[test]
fn a_template_can_run_its_own_script() {
    use std::os::unix::fs::PermissionsExt as _;
    let template = Template::python(&[
        ("version.txt", b"1\n"),
        ("scripts/set.sh", b"#!/bin/sh\necho 2 > version.txt\n"),
    ])
    .rules("[[edit]]\nfile = \"version.txt\"\ncommand = [\"scripts/set.sh\"]\nexpect = \"2\"\n");
    let script = template.repo.join("scripts/set.sh");
    fs::set_permissions(script, fs::Permissions::from_mode(0o755)).expect("chmod");
    template.commit();
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
    let out = template.rebrand(&orbit(), &["--keep-press"]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    let after = template.verify_as_new_project("janedev", "orbit-tools");
    assert_eq!(after.exit, Exit::Success, "{}", after.all());
}

/// The rules are not rewritten, so the old name in a rule's path is wrong after the press.
fn check_rule_path(rule: &str, package: &str, works: bool) {
    let path = format!("src/{package}/version.txt");
    let case = rule.replace("PATH", &path);
    let files: &[(&str, &[u8])] = &[
        ("src/acme_widget/version.txt", b"x\n"),
        ("NOTES.md", b"notes\n"),
    ];
    let template = Template::python(files).rules(&case);
    template.commit();
    let verify = template.verify(&[]);
    // The check of the new project needs the rules.
    let keep: &[&str] = if works { &["--keep-press"] } else { &[] };
    let out = template.rebrand(&orbit(), keep);
    if works {
        assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
        assert!(!verify.stderr.contains("refuses"), "{}", verify.all());
        assert_eq!(out.exit, Exit::Success, "{}", out.all());
        let after = template.verify_as_new_project("janedev", "orbit-tools");
        assert_eq!(after.exit, Exit::Success, "{}", after.all());
    } else {
        assert_eq!(verify.exit, Exit::Usage, "{}", verify.all());
        assert!(verify.stderr.contains(&path), "{}", verify.all());
        let hint = "write src/{package_name}/version.txt instead";
        assert!(verify.stderr.contains(hint), "{}", verify.all());
        assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
        assert!(out.stderr.contains("nothing written"), "{}", out.all());
        assert_eq!(template.status(), "", "{case}");
    }
}

#[test]
fn an_edit_rule_needs_the_package_placeholder() {
    let rule = format!("[[edit]]\nfile = \"PATH\"\ncommand = {PROGRAM}\nexpect = \"x\"\n");
    check_rule_path(&rule, "acme_widget", false);
    check_rule_path(&rule, "{package_name}", true);
}

#[test]
fn a_reset_rule_needs_the_package_placeholder() {
    let rule = "[rules]\nextra_exclude_files = [\"PATH\"]\n\n\
                [[reset]]\nfile = \"PATH\"\nstub = \"x\"\n";
    check_rule_path(rule, "acme_widget", false);
    check_rule_path(rule, "{package_name}", true);
}

/// The new text of a reset file can be in a folder that the press renames.
#[test]
fn a_stub_file_needs_the_package_placeholder() {
    let rule = "[rules]\nextra_exclude_files = [\"NOTES.md\"]\n\n\
                [[reset]]\nfile = \"NOTES.md\"\nstub_file = \"PATH\"\n";
    check_rule_path(rule, "acme_widget", false);
    check_rule_path(rule, "{package_name}", true);
}

/// Self-removal deletes a listed stub after the last press used it.
#[test]
fn a_listed_stub_file_can_use_the_package_placeholder() {
    let rules = "[rules]\nextra_exclude_files = [\"NOTES.md\"]\n\n\
                 [self_remove]\nfiles = [\"src/acme_widget/stub.md\"]\n\n\
                 [[reset]]\nfile = \"NOTES.md\"\nstub_file = \"src/{package_name}/stub.md\"\n\n\
                 [[reset]]\nfile = \"CHANGELOG.md\"\nstub_file = \"press/stubs/{package_name}.md\"\n";
    let template = Template::python(&[
        ("NOTES.md", b"old\n"),
        ("CHANGELOG.md", b"old\n"),
        ("src/acme_widget/stub.md", b"new\n"),
        ("press/stubs/acme_widget.md", b"new\n"),
    ])
    .rules(rules);
    template.commit();
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    assert_eq!(template.read("NOTES.md"), "new\n");
    assert_eq!(template.read("CHANGELOG.md"), "new\n");
    assert!(!template.repo.join("src/orbit_tools/stub.md").exists());
    assert!(!template.repo.join("press/stubs").exists());
}

#[test]
fn a_regenerate_rule_needs_the_package_placeholder() {
    let rule = format!(
        "[rules]\nextra_exclude_files = [\"PATH\"]\n\n\
         [[regenerate]]\nfile = \"PATH\"\ncommand = {PROGRAM}\n"
    );
    check_rule_path(&rule, "acme_widget", false);
    check_rule_path(&rule, "{package_name}", true);
}

/// The receipt records the removal at the old path, so `[[remove]]` needs no placeholder.
#[test]
fn a_remove_rule_works_with_the_old_package_name() {
    let rule = "[[remove]]\nfile = \"PATH\"\nreason = \"maintainers only\"\n";
    check_rule_path(rule, "acme_widget", true);
}

/// No placeholder can write the repository name, so the message must not suggest one.
#[test]
fn verify_refuses_a_rule_in_a_folder_named_after_the_repository() {
    let rules = format!(
        "[[edit]]\nfile = \"acme-widget/version.txt\"\ncommand = {PROGRAM}\nexpect = \"x\"\n"
    );
    let template = Template::python(&[("acme-widget/version.txt", b"x\n")]).rules(&rules);
    template.commit();
    let out = template.verify(&["--json"]);
    assert_eq!(out.exit, Exit::Usage, "{}", out.all());
    assert!(out.stdout.contains("rule_problems"), "{}", out.all());
    assert!(!out.stderr.contains("{package_name}"), "{}", out.all());
    let out = template.rebrand(&orbit(), &[]);
    assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
    assert_eq!(template.status(), "");
}

/// The path of the rule stays right if the new project keeps the package name.
#[test]
fn a_rule_with_the_package_folder_works_when_the_package_name_stays() {
    let rules = format!(
        "[[edit]]\nfile = \"src/acme_widget/version.txt\"\ncommand = {PROGRAM}\nexpect = \"x\"\n"
    );
    let template = Template::python(&[("src/acme_widget/version.txt", b"x\n")]).rules(&rules);
    template.commit();
    // The check of the new project needs the rules.
    let names = answers("acme_widget", "acme-widget", "orbit");
    let out = template.rebrand(&names, &["--keep-press"]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    let after = template.verify_as_new_project("janedev", "acme-widget");
    assert_eq!(after.exit, Exit::Success, "{}", after.all());
}

/// The output of a `[[regenerate]]` command is never searched, so it cannot supply a name (MCP template).
#[test]
fn a_lock_file_cannot_supply_a_missing_name() {
    let template = Template::node(&[
        ("package-lock.json", b"{}\n"),
        ("scripts/check.js", b"// acme_widget\n"),
    ])
    .rules(&format!(
        "[rules]\nextra_exclude_files = [\"package-lock.json\"]\n\n\
         [[regenerate]]\nfile = \"package-lock.json\"\ncommand = {PROGRAM}\n\n\
         [[remove]]\nfile = \"scripts/check.js\"\nreason = \"maintainers only\"\n"
    ));
    template.commit();
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
    let warning = "press rebrand refuses new names of this shape: unrelated";
    assert!(verify.stderr.contains(warning), "{}", verify.all());

    let mut names = answers("zephyr_core", "nimbus-svc", "orbit_ctl");
    names.push(("cli_name", "orbit-ctl"));
    for extra in [["--dry-run"].as_slice(), &[]] {
        let out = template.rebrand(&names, extra);
        assert_eq!(out.exit, Exit::Runtime, "{extra:?}: {}", out.all());
        assert!(out.stderr.contains("nothing written"), "{}", out.all());
        assert!(out.stderr.contains("zephyr_core"), "{}", out.all());
        assert_eq!(template.status(), "");
    }
    names[0].1 = "nimbus_svc";
    let out = template.rebrand(&names, &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

/// A command may change only its own file, and only the manifests in the root hold these names.
#[test]
fn a_nested_manifest_edit_does_not_hide_a_wrong_name() {
    let rules = format!(
        "[[edit]]\nfile = \"docs/pyproject.toml\"\ncommand = {PROGRAM}\nexpect = \"project\"\n"
    );
    let template =
        Template::python(&[("docs/pyproject.toml", b"[project]\nname = \"docs\"\n")]).rules(&rules);
    template.commit();
    let out = template.rebrand(&answers("acme_widget", "orbit-tools", "orbit"), &[]);
    assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
    assert!(out.stderr.contains("nothing written"), "{}", out.all());
    assert_eq!(template.status(), "");
}

fn rust_template(package: &str, repo: &str, cargo_names: &str) -> Template {
    let template = Template::new(
        &format!("https://github.com/acme-labs/{repo}.git"),
        &[
            ("package_name", package),
            ("repo_name", repo),
            ("app_name", "acmectl"),
            ("author", "Ann Smith"),
            ("email", "ann@example.com"),
            ("owner", "acme-labs"),
        ],
        &[
            (
                "Cargo.toml",
                b"[package]\nname = \"acme-widget\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                  authors = [\"Ann Smith <ann@example.com>\"]\n\n\
                  [[bin]]\nname = \"acmectl\"\npath = \"src/main.rs\"\n",
            ),
            ("src/lib.rs", b"pub fn run() {}\n"),
            ("src/main.rs", b"fn main() { acme_widget::run(); }\n"),
        ],
    );
    let source = template.read("press/press-source.toml");
    template.write("press/press-source.toml", format!("{source}{cargo_names}"));
    template.write("README.md", format!("{repo} has acmectl\n"));
    template
}

const CARGO_NAMES: &str =
    "\n[identity.cargo_names]\nacme_widget = \"acme-widget\"\nacmectl = \"acmectl\"\n";

/// The crate has the name of the package and of the repository, so a table cannot separate them.
#[test]
fn rebrand_does_not_suggest_a_crate_table_that_cannot_help() {
    let names = answers("zephyr", "nimbus-svc", "orbit");
    let template = rust_template("acme_widget", "acme-widget", "");
    template.commit();
    let out = template.rebrand(&names, &[]);
    assert_eq!(out.exit, Exit::Usage, "{}", out.all());
    assert!(!out.all().contains("cargo_names]"), "{}", out.all());
    for text in ["package_name", "repo_name", "nimbus_svc", "'acme-widget'"] {
        assert!(out.all().contains(text), "{text}: {}", out.all());
    }
    let out = template.rebrand(&answers("nimbus_svc", "nimbus-svc", "orbit"), &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

/// Where the message does suggest the table, following it must work.
#[test]
fn the_suggested_crate_table_works() {
    let names = answers("zephyr_core", "nimbus-svc", "orbit");
    let template = rust_template("acme_widget", "widget-home", "");
    template.commit();
    let out = template.rebrand(&names, &[]);
    assert_eq!(out.exit, Exit::Usage, "{}", out.all());
    assert!(out.all().contains(CARGO_NAMES.trim()), "{}", out.all());

    let template = rust_template("acme_widget", "widget-home", CARGO_NAMES);
    template.commit();
    let verify = template.verify(&[]);
    assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
    let file = template.repo.with_file_name("crates.toml");
    let table = "\n[answers.cargo_names]\nacme_widget = \"zephyr-core\"\nacmectl = \"orbit\"\n";
    fs::write(&file, format!("{}{table}", self::names("answers", &names))).expect("answers");
    let (target, file) = (template.repo.to_string_lossy(), file.to_string_lossy());
    let out = press(&["rebrand", "--target", &target, "--config", &file]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    assert!(template.read("Cargo.toml").contains("zephyr-core"));
}

/// Even when the generator follows the rule, its output paths cannot keep the old package.
#[test]
fn a_generated_folder_cannot_keep_a_changed_package_name() {
    let rules = "[[regenerate]]\ndir = \"generated/acme_widget\"\n\
                 command = [\"sh\", \"-c\", \"mkdir -p generated/acme_widget && echo ok > generated/acme_widget/v.txt\"]\n\
                 verify_exempt = true\nreason = \"built by a command\"\n";
    for files in [
        [].as_slice(),
        &[("generated/acme_widget/v.txt", b"original\n".as_slice())],
    ] {
        let template = Template::python(files).rules(rules);
        template.commit();
        let verify = template.verify(&[]);
        let out = template.rebrand(&orbit(), &[]);
        assert_eq!(verify.exit, Exit::Usage, "{}", verify.all());
        assert!(
            verify.stderr.contains("generated/acme_widget"),
            "{}",
            verify.all()
        );
        assert!(verify.stderr.contains("{package_name}"), "{}", verify.all());
        assert_eq!(out.exit, Exit::Usage, "{}", out.all());
        assert!(out.stderr.contains("nothing written"), "{}", out.all());
        assert_eq!(template.status(), "");

        // The check of the new project needs the rules.
        let names = answers("acme_widget", "acme-widget", "orbit");
        let same = template.rebrand(&names, &["--keep-press"]);
        assert_eq!(same.exit, Exit::Success, "{}", same.all());
        assert_eq!(template.read("generated/acme_widget/v.txt"), "ok\n");
        let after = template.verify_as_new_project("janedev", "acme-widget");
        assert_eq!(after.exit, Exit::Success, "{}", after.all());
    }
}

/// The press writes the new package name into the folder of the rule, even if the folder is not there yet.
#[test]
fn a_generated_folder_may_use_the_package_placeholder() {
    let rules = "[[regenerate]]\ndir = \"generated/{package_name}\"\n\
                 command = [\"sh\", \"-c\", \"mkdir -p generated/orbit_tools && echo ok > generated/orbit_tools/v.txt\"]\n\
                 verify_exempt = true\nreason = \"built by a command\"\n";
    for files in [
        [].as_slice(),
        &[("generated/acme_widget/v.txt", b"ok\n".as_slice())],
    ] {
        let template = Template::python(files).rules(rules);
        template.commit();
        let verify = template.verify(&[]);
        assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
        let out = template.rebrand(&orbit(), &["--keep-press"]);
        assert_eq!(out.exit, Exit::Success, "{}", out.all());
        assert_eq!(template.read("generated/orbit_tools/v.txt"), "ok\n");
        let after = template.verify_as_new_project("janedev", "orbit-tools");
        assert_eq!(after.exit, Exit::Success, "{}", after.all());
    }
}

/// A `[[verify.ignore]]` entry lets a generated file hold the new name, so its command can supply it.
#[test]
fn a_command_can_write_a_missing_name_into_a_file_it_generates() {
    let ignore = "\n[[verify.ignore]]\nfield = \"app_name\"\nfile = \"gen/app.txt\"\n\
                  reason = \"built by a command\"\n";
    let file = "[rules]\nextra_exclude_files = [\"gen/app.txt\"]\n\n\
                [[regenerate]]\nfile = \"gen/app.txt\"\ncommand = [\"sh\", \"gen.sh\"]\n";
    let folder = "[[regenerate]]\ndir = \"gen\"\ncommand = [\"sh\", \"gen.sh\"]\n";
    let template = |rules: &str| {
        let template = Template::python(&[
            ("gen/app.txt", b"acmectl\n"),
            (
                "gen.sh",
                b"mkdir -p gen; printf 'quartz%s\\n' ctl > gen/app.txt\n",
            ),
        ])
        .rules(rules);
        template.write(
            "pyproject.toml",
            "[project]\nname = \"acme-widget\"\n\
             authors = [{ name = \"Ann Smith\", email = \"ann@example.com\" }]\n",
        );
        template.commit();
        template
    };
    let names = answers("orbit_tools", "orbit-tools", "quartzctl");
    for rule in [file, folder] {
        let accepted = template(&format!("{rule}{ignore}"));
        let verify = accepted.verify(&[]);
        assert_eq!(verify.exit, Exit::Success, "{rule}: {}", verify.all());
        let out = accepted.rebrand(&names, &[]);
        assert_eq!(out.exit, Exit::Success, "{rule}: {}", out.all());
        assert_eq!(accepted.read("gen/app.txt"), "quartzctl\n");

        // Without the entry, the last check would refuse the name that the command writes.
        let refused = template(rule);
        let out = refused.rebrand(&names, &[]);
        assert_eq!(out.exit, Exit::Runtime, "{rule}: {}", out.all());
        assert!(out.stderr.contains("nothing written"), "{}", out.all());
        assert_eq!(refused.status(), "");
    }
}

/// Following the example in the message must work, so each name in it must be valid for its field.
#[test]
fn the_suggested_matching_names_work() {
    let identity = [
        ("package_name", "acme_widget"),
        ("repo_name", "widget-home"),
        ("app_name", "acmectl"),
        ("author", "Ann Smith"),
        ("email", "ann@example.com"),
        ("owner", "acme-widget"),
    ];
    let files: [(&str, &[u8]); 2] = [
        (
            "Cargo.toml",
            b"[package]\nname = \"acme-widget\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
              authors = [\"Ann Smith <ann@example.com>\"]\n",
        ),
        ("src/lib.rs", b"// acme_widget and acmectl\n"),
    ];
    let template = Template::new(
        "https://github.com/acme-widget/widget-home.git",
        &identity,
        &files,
    );
    template.write("README.md", "widget-home\n");
    template.commit();
    let wanted = |package, owner| {
        let mut names = answers(package, "nimbus-home", "orbit");
        names.retain(|(field, _)| *field != "owner");
        names.push(("owner", owner));
        names
    };

    let out = template.rebrand(&wanted("zephyr_core", "42labs"), &[]);
    assert_eq!(out.exit, Exit::Usage, "{}", out.all());
    let example = "For example: package_name = \"zephyr_core\", owner = \"zephyr-core\"";
    assert!(out.all().contains(example), "{}", out.all());

    let out = template.rebrand(&wanted("zephyr_core", "zephyr-core"), &[]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

/// Templates with crate names are not tried with other names, so only the rule check can see this.
#[test]
fn verify_checks_rule_paths_in_a_template_with_crate_names() {
    let template = rust_template("acme_widget", "acme-widget", CARGO_NAMES).rules(&format!(
        "[[edit]]\nfile = \"crates/acme_widget/v.txt\"\ncommand = {PROGRAM}\nexpect = \"x\"\n"
    ));
    template.write("crates/acme_widget/v.txt", "x\n");
    template.commit();
    let out = template.verify(&[]);
    assert_eq!(out.exit, Exit::Usage, "{}", out.all());
    assert!(
        out.stderr.contains("crates/{package_name}/v.txt"),
        "{}",
        out.all()
    );
}

/// No command can repair a rule, so a pending one must not turn the refusal into a warning.
#[test]
fn a_manifest_edit_does_not_hide_a_broken_rule() {
    let edit = |path: &str, expect: &str| {
        format!("[[edit]]\nfile = \"{path}\"\ncommand = {PROGRAM}\nexpect = \"{expect}\"\n\n")
    };
    let manifest = edit("pyproject.toml", "project");
    for rules in [
        edit("src/acme_widget/version.txt", "x"),
        format!(
            "[rules]\nextra_exclude_dirs = [\"orbit_tools\"]\n\n{}",
            edit("src/{package_name}/version.txt", "x")
        ),
        "[rules]\nextra_exclude_files = [\"log.txt\"]\n\n[[reset]]\nfile = \"log.txt\"\n\
         stub_file = \"src/acme_widget/stub.txt\"\n\n"
            .to_owned(),
    ] {
        let template = Template::python(&[
            ("src/acme_widget/version.txt", b"x\n"),
            ("src/acme_widget/stub.txt", b"new\n"),
            ("log.txt", b"old\n"),
        ])
        .rules(&format!("{rules}{manifest}"));
        template.commit();
        let out = template.rebrand(&orbit(), &[]);
        assert_eq!(out.exit, Exit::Runtime, "{rules}: {}", out.all());
        assert!(
            out.stderr.contains("nothing written"),
            "{rules}: {}",
            out.all()
        );
        assert_eq!(template.status(), "", "{rules}");
    }
}

/// The press cannot move a submodule, so its path must not contain an old name.
#[test]
fn a_submodule_path_with_an_old_name_is_refused_before_writing() {
    let excluded = "[rules]\nextra_exclude_dirs = [\"vendor\"]\nverify_ignore = [\"vendor\"]\n";
    for (path, rules, exit) in [
        ("vendor/acmectl", "", Exit::Runtime),
        ("vendor/acmectl", excluded, Exit::Runtime),
        ("src/acme_widget/vendored", "", Exit::Usage),
    ] {
        let template = Template::python(&[]).rules(rules);
        let modules =
            format!("[submodule \"lib\"]\n\tPath = {path} # a = b\n\turl = https://x.test/l\n");
        template.write(".gitmodules", modules);
        template.commit();
        add_submodule(&template, path);
        let verify = template.verify(&[]);
        assert_eq!(verify.exit, Exit::Runtime, "{}", verify.all());
        assert!(verify.stderr.contains(path), "{}", verify.all());
        let before = template.status();
        let out = template.rebrand(&orbit(), &[]);
        assert_eq!(out.exit, exit, "{}", out.all());
        assert!(out.stderr.contains(path), "{}", out.all());
        assert_eq!(template.status(), before, "{path}");
    }
}

/// The package name can turn a harmless path into the path of the rules themselves.
#[test]
fn a_rule_cannot_write_a_press_file_through_the_package_name() {
    let path = "press/press-{package_name}.toml";
    for rule in [
        format!(
            "[rules]\nextra_exclude_files = [\"{path}\"]\n\n\
             [[reset]]\nfile = \"{path}\"\nstub = \"x\"\n"
        ),
        format!("[[edit]]\nfile = \"{path}\"\ncommand = {PROGRAM}\nexpect = \"x\"\n"),
    ] {
        let template = Template::python(&[]).rules(&rule);
        for file in ["press/press-source.toml", "pyproject.toml"] {
            let text = template.read(file);
            let text = text.replace("acme_widget", "rules");
            template.write(
                file,
                text.replace(
                    "name = \"acme-widget\"\nauthors",
                    "name = \"rules\"\nauthors",
                ),
            );
        }
        fs::rename(
            template.repo.join("src/acme_widget"),
            template.repo.join("src/rules"),
        )
        .expect("rename");
        template.commit();
        let out = template.verify(&[]);
        assert_eq!(out.exit, Exit::Usage, "{rule}: {}", out.all());
        let error = format!("may not target press-owned control file {RULES:?}");
        assert!(out.stderr.contains(&error), "{rule}: {}", out.all());
    }
}

#[test]
fn verify_json_keeps_its_details_when_it_refuses() {
    let template = Template::python(&[]).rules("[verify]\nextra_fields = [\"a\\nerror: abc\"]\n");
    template.commit();
    let out = template.verify(&["--json"]);
    let data: serde_json::Value = serde_json::from_str(&out.stdout).expect("json");
    let message = data["error"]["message"].as_str().expect("message");
    assert!(message.starts_with("preflight failed"), "{message}");
    assert!(message.contains("error: abc"), "{message}");

    for (file, rules, key) in [
        (
            "a.txt",
            "[[reset]]\nfile = \"CHANGELOG.md\"\nstub = \"x\"\n",
            "rule_problems",
        ),
        ("Acmectl-er.txt", "", "undeclared_names"),
    ] {
        let template = Template::python(&[(file, b"Acmectl-er\n")]).rules(rules);
        if key == "rule_problems" {
            template.write(file, "plain\n");
        }
        template.commit();
        add_submodule(&template, "vendor/sub");
        let out = template.verify(&["--json"]);
        let data: serde_json::Value = serde_json::from_str(&out.stdout).expect("json");
        assert!(data[key].is_array(), "{key}: {data}");
        assert_eq!(data["unavailable_submodules"][0], "vendor/sub", "{data}");
        if key == "rule_problems" {
            assert_eq!(data["rules_checked"], true, "{data}");
        }
    }
}

/// Run `press verify`, and `press rebrand` with and without `--keep-press`, each on a new template.
fn run_both(make: impl Fn() -> Template + Sync, check: impl Fn(&str, &Out, &Template) + Sync) {
    let (make, check) = (&make, &check);
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let template = make();
            let out = template.verify(&[]);
            assert_eq!(template.status(), "", "press verify changed files");
            check("verify", &out, &template);
        });
        for extra in [["--keep-press"].as_slice(), &[]] {
            scope.spawn(move || {
                let template = make();
                let out = template.rebrand(&orbit(), extra);
                check("rebrand", &out, &template);
            });
        }
    });
}

/// Both commands accept the template, also for the other shapes of names.
#[cfg(unix)]
fn check_accepted(make: impl Fn() -> Template + Sync) {
    run_both(make, |command, out, _| {
        assert_eq!(out.exit, Exit::Success, "{command}: {}", out.all());
        assert!(!out.stderr.contains("refuses"), "{command}: {}", out.all());
    });
}

/// Both commands refuse the template before writing, and name the cause once.
fn check_refused(make: impl Fn() -> Template + Sync, cause: &str) {
    run_both(make, |command, out, template| {
        assert_eq!(out.exit, Exit::Usage, "{command}: {}", out.all());
        let found = out.stderr.matches(cause).count();
        assert_eq!(found, 1, "{command}: {cause}: {}", out.all());
        assert_eq!(template.status(), "", "{command}");
    });
}

/// A generated file, and the start of the rule that builds it.
#[cfg(unix)]
const OUT: &str = "[rules]\nextra_exclude_files = [\"out.txt\"]\n\n\
                   [[regenerate]]\nfile = \"out.txt\"\n";

#[cfg(unix)]
fn template_with_tool(exclude: bool) -> Template {
    let rules = format!("{OUT}command = [\".tools/gen\"]\n");
    let template = Template::python(&[("out.txt", b"old\n")]).rules(&rules);
    template.commit();
    if exclude {
        fs::write(template.repo.join(".git/info/exclude"), "/.tools/\n").expect("write");
    }
    template
}

#[cfg(unix)]
fn install_tool(repo: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let program = repo.join(".tools/gen");
    fs::create_dir_all(repo.join(".tools")).expect("mkdir");
    fs::write(&program, "#!/bin/sh\necho new > out.txt\n").expect("write");
    fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// The private copies have no ignored files, so they must know that Git ignores the program.
#[cfg(unix)]
#[test]
fn a_program_that_only_info_exclude_ignores_works() {
    check_accepted(|| {
        let template = template_with_tool(true);
        install_tool(&template.repo);
        template
    });
}

#[cfg(unix)]
#[test]
fn a_program_that_only_the_configured_excludes_file_ignores_works() {
    check_accepted(|| {
        let template = template_with_tool(false);
        let excludes = template.repo.with_file_name("excludes");
        fs::write(&excludes, "/.tools/").expect("write");
        let path = excludes.to_string_lossy();
        git(&template.repo, &["config", "core.excludesFile", &path]);
        install_tool(&template.repo);
        template
    });
}

/// A linked worktree uses the `info/exclude` of its main repository.
#[cfg(unix)]
#[test]
fn a_program_that_info_exclude_ignores_works_in_a_linked_worktree() {
    check_accepted(|| {
        let mut template = template_with_tool(true);
        let worktree = template.repo.with_file_name("linked");
        let path = worktree.to_string_lossy();
        let args = ["worktree", "add", "-q", "-b", "new", &path];
        git(&template.repo, &args);
        install_tool(&worktree);
        template.repo = worktree;
        template
    });
}

#[cfg(unix)]
#[test]
fn a_missing_program_that_nothing_ignores_is_a_mistake_in_the_rule() {
    check_refused(
        || template_with_tool(false),
        "executable '.tools/gen' not found",
    );
}

/// A rule that runs `command`, next to a rule that removes `removed`.
#[cfg(unix)]
fn template_with_removal(command: &str, removed: &str) -> Template {
    use std::os::unix::fs::{PermissionsExt as _, symlink};
    let script = b"#!/bin/sh\necho new > out.txt\n".as_slice();
    let rules = format!(
        "{OUT}command = {command}\n\n[[remove]]\n{removed}\nreason = \"maintainers only\"\n"
    );
    let template = Template::python(&[
        ("out.txt", b"old\n"),
        ("tools/t.sh", script),
        ("packages/web/tools/t.sh", script),
    ])
    .rules(&rules);
    for path in ["tools/t.sh", "packages/web/tools/t.sh"] {
        let mode = fs::Permissions::from_mode(0o755);
        fs::set_permissions(template.repo.join(path), mode).expect("chmod");
    }
    symlink("tools/t.sh", template.repo.join("rel")).expect("symlink");
    template.commit();
    template
}

#[cfg(unix)]
const REMOVED_FILE: &str = "file = \"tools/t.sh\"";

#[cfg(unix)]
const REMOVED_FOLDER: &str = "dir = \"tools\"";

#[cfg(unix)]
#[test]
fn a_program_may_not_link_to_a_removed_file() {
    for (removed, name) in [(REMOVED_FILE, "tools/t.sh,"), (REMOVED_FOLDER, "tools/,")] {
        let cause = format!("argument './rel' uses {name} which [[remove]] deletes");
        check_refused(|| template_with_removal("[\"./rel\"]", removed), &cause);
    }
}

#[cfg(unix)]
#[test]
fn an_argument_may_not_reach_a_removed_file() {
    for (command, argument) in [
        (r#"["sh", "tools/t.sh"]"#, "tools/t.sh"),
        (r#"["sh", "rel"]"#, "rel"),
        (r#"["sh", "-c", "sh tools/t.sh"]"#, "sh tools/t.sh"),
    ] {
        let cause = format!("argument '{argument}' uses tools/t.sh, which [[remove]] deletes");
        check_refused(|| template_with_removal(command, REMOVED_FILE), &cause);
    }
}

#[cfg(unix)]
#[test]
fn an_argument_may_not_reach_a_removed_folder() {
    let cause = "argument 'sh tools/t.sh' uses tools/, which [[remove]] deletes";
    let command = r#"["sh", "-c", "sh tools/t.sh"]"#;
    check_refused(|| template_with_removal(command, REMOVED_FOLDER), cause);
}

#[cfg(unix)]
#[test]
fn a_command_may_use_a_file_with_the_same_path_in_another_folder() {
    let command =
        r#"["sh", "-c", "(cd packages/web && sh tools/t.sh && cp out.txt ../../out.txt)"]"#;
    check_accepted(|| template_with_removal(command, REMOVED_FILE));
}

#[cfg(unix)]
#[test]
fn a_command_may_write_a_removed_path_again() {
    let command =
        r#"["sh", "-c", "mkdir -p tools && echo new > tools/t.sh && cp tools/t.sh out.txt"]"#;
    check_accepted(|| template_with_removal(command, REMOVED_FOLDER));
}

/// The script fails at a path that it builds from a `cd`, or at the removed folder itself.
#[cfg(unix)]
#[test]
fn a_script_may_not_need_a_removed_path() {
    for (script, removed, name) in [
        (
            "cd tools && sh t.sh && cp out.txt ..",
            REMOVED_FILE,
            "tools/t.sh,",
        ),
        ("ls tools > out.txt", REMOVED_FOLDER, "tools/,"),
        (
            "grep [a-z] tools/t.sh > out.txt",
            REMOVED_FILE,
            "tools/t.sh,",
        ),
    ] {
        let command = format!(r#"["sh", "-c", "{script}"]"#);
        let cause = format!("argument '{script}' uses {name} which [[remove]] deletes");
        check_refused(|| template_with_removal(&command, removed), &cause);
    }
}

/// These work without the file, so both commands only warn.
#[cfg(unix)]
#[test]
fn a_script_may_mention_a_removed_path() {
    for script in [
        "if test -f tools/t.sh; then sh tools/t.sh; else echo new > out.txt; fi",
        "cat tools/t.sh > out.txt 2>/dev/null || echo new > out.txt",
        "ls | grep -v tools/t.sh > out.txt",
        "git checkout HEAD -- tools && sh tools/t.sh",
        "exec cp packages/web/tools/t.sh out.txt; cat tools/t.sh",
    ] {
        let command = format!(r#"["sh", "-c", "{script}"]"#);
        run_both(
            || template_with_removal(&command, REMOVED_FILE),
            |command, out, _| {
                assert_eq!(
                    out.exit,
                    Exit::Success,
                    "{command}: {script}: {}",
                    out.all()
                );
                let warning = "may need tools/t.sh, which [[remove]] deletes";
                assert!(
                    out.stderr.contains(warning),
                    "{command}: {script}: {}",
                    out.all()
                );
            },
        );
    }
}

/// The script has another way if the first one fails, so this is not certain.
#[cfg(unix)]
#[test]
fn both_commands_warn_about_the_name_of_a_removed_file() {
    let command = r#"["sh", "-c", "cd tools && sh t.sh || echo new > ../out.txt"]"#;
    let template = template_with_removal(command, REMOVED_FILE);
    let warning = "may need tools/t.sh, which [[remove]] deletes before the command runs.";
    let outputs = [
        template.verify(&[]),
        template.rebrand(&orbit(), &["--dry-run", "--quiet", "--keep-press"]),
        template.rebrand(&orbit(), &["--dry-run", "--quiet"]),
    ];
    for out in outputs {
        assert_eq!(out.exit, Exit::Success, "{}", out.all());
        assert_eq!(out.stderr.matches(warning).count(), 1, "{}", out.all());
    }
    let json = template.verify(&["--json"]);
    let data: serde_json::Value = serde_json::from_str(&json.stdout).expect("JSON");
    let warning = &data["command_warnings"][0];
    assert_eq!(warning["listed_file"], "tools/t.sh", "{data}");
    assert_eq!(warning["table"], "[[remove]]", "{data}");
}

/// A Cargo workspace with the crates `xtask` and `xa`, and a rule that deletes `xtask`.
fn template_without_crate(workspace: &str, rules: &str, cargo_names: &str) -> Template {
    let template = template_with_crates(["xtask", "xa"], workspace, rules, cargo_names);
    template.commit();
    template
}

fn template_with_crates(
    folders: [&str; 2],
    workspace: &str,
    rules: &str,
    cargo_names: &str,
) -> Template {
    let template = rust_template("acme_widget", "acme-widget", cargo_names).rules(rules);
    let manifest = template.read("Cargo.toml");
    template.write(
        "Cargo.toml",
        format!("{manifest}\n[workspace]\n{workspace}\n"),
    );
    for folder in folders {
        let name = folder.rsplit('/').next().expect("name");
        let manifest =
            format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n");
        template.write(&format!("{folder}/Cargo.toml"), manifest);
        template.write(&format!("{folder}/src/lib.rs"), "\n");
    }
    template
}

const REMOVED_CRATE: &str = "[[remove]]\ndir = \"xtask\"\nreason = \"template only\"\n";
const REMOVED_CRATE_FILES: &str = "\
    [[remove]]\nfile = \"xtask/Cargo.toml\"\nreason = \"template only\"\n\n\
    [[remove]]\nfile = \"xtask/src/lib.rs\"\nreason = \"template only\"\n";
const LISTED_CRATE: &str = "[self_remove]\nfiles = [\"xtask/Cargo.toml\", \"xtask/src/lib.rs\"]\n";

/// Cargo can read the manifests of the workspace.
#[track_caller]
fn check_cargo_accepts(template: &Template) {
    let out = Command::new("cargo")
        .args([
            "metadata",
            "--offline",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .current_dir(&template.repo)
        .output()
        .expect("spawn cargo");
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(out.status.success(), "{text}");
}

/// A pattern in `members` still matches the other crate. No empty folder may stay, because the
/// pattern would match it too.
#[test]
fn a_crate_that_a_pattern_matches_can_be_removed() {
    for (workspace, rules) in [
        ("members = [\"x*\"]", REMOVED_CRATE_FILES),
        ("members = [\"x*\"]", LISTED_CRATE),
        ("members = [\"xa\"]\nexclude = [\"xtask\"]", REMOVED_CRATE),
    ] {
        run_both(
            || template_without_crate(workspace, rules, ""),
            |command, out, template| {
                assert_eq!(out.exit, Exit::Success, "{command}: {}", out.all());
                assert!(!out.stderr.contains("Cargo.toml: "), "{}", out.all());
                check_cargo_accepts(template);
            },
        );
    }
}

#[test]
fn a_removed_crate_may_not_be_named_in_the_manifest() {
    for (workspace, cause) in [
        ("members = [\"xtask\", \"xa\"]", "members names xtask"),
        (
            "members = [\"xt*\", \"xa\"]",
            "members pattern \"xt*\" matches nothing",
        ),
        (
            "members = [\"x*\"]\ndefault-members = [\"xtask\"]",
            "default-members names xtask",
        ),
        (
            "members = [\"x*\"]\n[dependencies]\nxtask = { path = \"xtask\" }",
            "dependency \"xtask\" is in xtask",
        ),
    ] {
        check_refused(
            || template_without_crate(workspace, REMOVED_CRATE, ""),
            cause,
        );
    }
}

/// `--keep-press` keeps the crate, so the manifest stays right.
#[test]
fn a_crate_that_self_removal_deletes_may_not_be_named() {
    let cause = "members names xtask, but [self_remove] files deletes that crate";
    let template = template_without_crate("members = [\"xtask\", \"xa\"]", LISTED_CRATE, "");
    for out in [template.verify(&[]), template.rebrand(&orbit(), &[])] {
        assert_eq!(out.exit, Exit::Usage, "{}", out.all());
        assert_eq!(out.stderr.matches(cause).count(), 1, "{}", out.all());
        assert_eq!(template.status(), "");
    }
    let out = template.rebrand(&orbit(), &["--keep-press"]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

#[test]
fn a_block_can_hold_the_entry_of_a_crate_that_self_removal_deletes() {
    let workspace = "members = [\n  \"xa\",\n  # press:template-only start\n  \"xtask\",\n  # press:template-only end\n]";
    let rules = format!("{LISTED_CRATE}blocks = [\"Cargo.toml\"]\n");
    run_both(
        || template_without_crate(workspace, &rules, ""),
        |command, out, template| {
            assert_eq!(out.exit, Exit::Success, "{command}: {}", out.all());
            assert!(!out.stderr.contains("Cargo.toml: "), "{}", out.all());
            check_cargo_accepts(template);
        },
    );
}

/// The new project keeps the entry, although no manifest has the name any more.
#[test]
fn a_removed_crate_may_be_in_the_table_of_crate_names() {
    let table = format!("{CARGO_NAMES}xtask = \"xtask\"\nxa = \"xa\"\n");
    let names = "\n[answers.cargo_names]\nacme_widget = \"orbit-tools\"\nacmectl = \"orbit\"\n\
                 xtask = \"xtask\"\nxa = \"xa\"\n";
    let check = |rules: &str, extra: &str| {
        let template = template_without_crate("members = [\"x*\"]", rules, &table);
        let verify = template.verify(&[]);
        assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
        let file = template.repo.with_file_name("crates.toml");
        let answers = self::names("answers", &orbit());
        fs::write(&file, format!("{answers}{names}")).expect("answers");
        let (target, file) = (template.repo.to_string_lossy(), file.to_string_lossy());
        let out = press(&["rebrand", "--target", &target, "--config", &file, extra]);
        assert_eq!(out.exit, Exit::Success, "{extra}: {}", out.all());
        if extra == "--keep-press" {
            let after = template.verify_as_new_project("janedev", "orbit-tools");
            assert_eq!(after.exit, Exit::Success, "{}", after.all());
            let warning = "warning: cargo_names: source-config declares ['xtask'] but no Cargo \
                           manifest contains that name.";
            assert!(after.stderr.contains(warning), "{}", after.all());
            // A name that is wrong for another reason is in the warning too.
            let text = template.read("xa/Cargo.toml");
            template.write("xa/Cargo.toml", text.replace("\"xa\"", "\"acmectl\""));
            let after = template.verify_as_new_project("janedev", "orbit-tools");
            let warning = "source-config declares ['xa', 'xtask'] but no Cargo manifest";
            assert!(after.stderr.contains(warning), "{}", after.all());
        }
    };
    std::thread::scope(|scope| {
        scope.spawn(|| check(REMOVED_CRATE, "--keep-press"));
        scope.spawn(|| check(REMOVED_CRATE, "--remove-press"));
        scope.spawn(|| check(LISTED_CRATE, "--remove-press"));
        // The list is off in the rules, but the option uses it.
        scope.spawn(|| {
            check(
                &format!("{LISTED_CRATE}enabled = false\n"),
                "--remove-press",
            )
        });
    });
}

/// A list that is not used, because `press` stays, does not hide a wrong name.
#[test]
fn a_list_that_is_off_does_not_hide_a_wrong_crate_name() {
    let table = format!("{CARGO_NAMES}xtask = \"xtask\"\n");
    let cause = "declares ['xtask'] but no Cargo manifest contains that name";
    let rules = format!("{LISTED_CRATE}enabled = false\n");
    let template = rust_template("acme_widget", "acme-widget", &table).rules(&rules);
    template.commit();
    for out in [template.verify(&[]), template.rebrand(&orbit(), &[])] {
        assert_eq!(out.exit, Exit::Usage, "{}", out.all());
        assert!(out.all().contains(cause), "{}", out.all());
    }
}

/// Another removed folder does not hide a name that no manifest has.
#[test]
fn a_removed_folder_without_a_crate_does_not_hide_a_wrong_crate_name() {
    let rules = "[[remove]]\ndir = \"notes\"\nreason = \"template only\"\n";
    let template = rust_template("acme_widget", "acme-widget", CARGO_NAMES).rules(rules);
    template.write("notes/a.md", "a\n");
    template.commit();
    let file = template.repo.with_file_name("crates.toml");
    let answers = self::names("answers", &orbit());
    let table = "\n[answers.cargo_names]\nacme_widget = \"orbit-tools\"\nacmectl = \"orbit\"\n";
    fs::write(&file, format!("{answers}{table}")).expect("answers");
    let (target, file) = (template.repo.to_string_lossy(), file.to_string_lossy());
    let out = press(&[
        "rebrand",
        "--target",
        &target,
        "--config",
        &file,
        "--keep-press",
    ]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());

    let text = template.read("Cargo.toml");
    let changed = text.replace("name = \"orbit\"", "name = \"other\"");
    assert_ne!(changed, text);
    template.write("Cargo.toml", changed);
    let after = template.verify_as_new_project("janedev", "orbit-tools");
    assert_eq!(after.exit, Exit::Usage, "{}", after.all());
    let cause = "declares ['orbit'] but no Cargo manifest contains that name";
    assert!(after.stderr.contains(cause), "{}", after.all());
}

/// The refusal recommends such a command. `press verify` does not run it, so both commands warn.
#[cfg(unix)]
#[test]
fn a_command_can_remove_the_entry_of_a_removed_crate() {
    const SED: &str = r#"sed 's|, "crates/xtask"||' Cargo.toml > t && cat t > Cargo.toml && rm t"#;
    let generated = "[rules]\nextra_exclude_files = [\"gen.txt\"]\n\n\
                     [[regenerate]]\nfile = \"gen.txt\"\ncommand = [\"cp\", \"made.txt\", \"gen.txt\"]\n\n\
                     [[verify.ignore]]\nfield = \"app_name\"\nfile = \"gen.txt\"\n\
                     reason = \"built by a command\"\n\n\
                     [[remove]]\ndir = \"crates/xtask\"\nreason = \"template only\"\n\n\
                     [self_remove]\nfiles = [\"notes.md\"]\n\n";
    for (command, other_rules) in [
        (
            "['sh', 'fix.sh', '--drop=crates/xtask']".to_owned(),
            "[self_remove]\nfiles = [\"crates/xtask/Cargo.toml\", \"crates/xtask/src/lib.rs\"]\n\n",
        ),
        // The check of the name in `gen.txt` also reads the manifest.
        (format!("['sh', '-c', \"\"\"{SED}\"\"\"]"), generated),
    ] {
        let rules = format!(
            "{other_rules}\
             [[edit]]\nfile = \"Cargo.toml\"\nexpect = \"crates/xa\"\ncommand = {command}\n"
        );
        let warning = "Cargo.toml: workspace members names crates/xtask";
        let make = || {
            let members = "members = [\"crates/xa\", \"crates/xtask\"]";
            let folders = ["crates/xtask", "crates/xa"];
            let template = template_with_crates(folders, members, &rules, "");
            template.write("fix.sh", SED);
            template.write("made.txt", "nothing\n");
            template.write("notes.md", "nothing\n");
            if rules.contains("gen.txt") {
                template.write("gen.txt", "acmectl\n");
            }
            template.commit();
            template
        };
        run_both(make, |name, out, template| {
            assert_eq!(out.exit, Exit::Success, "{name}: {command}: {}", out.all());
            if name == "verify" {
                let warning = format!("warning: {warning}");
                assert!(out.stderr.contains(&warning), "{}", out.all());
            } else {
                check_cargo_accepts(template);
            }
        });
        let json = make().verify(&["--json"]);
        let data: serde_json::Value = serde_json::from_str(&json.stdout).expect("JSON");
        let found = data["warnings"][0].as_str().unwrap_or_default();
        assert!(found.starts_with(warning), "{data}");
    }
}

/// The command changes the manifest, but leaves the entry. Cargo cannot load the project.
#[test]
fn a_command_that_leaves_the_entry_of_a_removed_crate_fails() {
    let command = if cfg!(windows) {
        r#"["cmd", "/c", "echo # done>> Cargo.toml"]"#
    } else {
        r##"["sh", "-c", "echo '# done' >> Cargo.toml"]"##
    };
    let edit =
        format!("[[edit]]\nfile = \"Cargo.toml\"\nexpect = \"# done\"\ncommand = {command}\n\n");
    let inherited = "members = [\"x*\"]\n[workspace.dependencies]\n\
                     helper = { package = \"xtask\", path = \"xtask\" }";
    for (workspace, dependency, text) in [
        (
            "members = [\"x*\"]\ndefault-members = [\"xtask\"]",
            "",
            "Cargo.toml: workspace default-members names xtask",
        ),
        (
            inherited,
            "\n[dependencies]\nhelper.workspace = true\n",
            "xa/Cargo.toml: dependency \"helper\" is in xtask",
        ),
    ] {
        let rules = format!("{edit}{REMOVED_CRATE}");
        let make = || {
            let template = template_with_crates(["xtask", "xa"], workspace, &rules, "");
            let manifest = template.read("xa/Cargo.toml");
            template.write("xa/Cargo.toml", format!("{manifest}{dependency}"));
            template.commit();
            template
        };
        run_both(make, |command, out, template| {
            assert!(out.stderr.contains(text), "{command}: {}", out.all());
            if command == "verify" {
                assert_eq!(out.exit, Exit::Success, "{}", out.all());
                return;
            }
            assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
            assert!(out.stderr.contains("no receipt written"), "{}", out.all());
            assert!(out.stderr.contains("restore with `git"), "{}", out.all());
            assert!(!template.repo.join("press/press-receipt.toml").exists());
        });
    }
}

/// The check writes small manifests for deleted crates into its private copy. A file that this press
/// does not delete gets none, and no link leads out of the copy.
#[cfg(unix)]
#[test]
fn verify_writes_nothing_through_a_link() {
    let rules = "[rules]\nextra_exclude_files = [\"gen.txt\"]\n\n\
                 [[regenerate]]\nfile = \"gen.txt\"\ncommand = [\"cp\", \"made.txt\", \"gen.txt\"]\n\n\
                 [[verify.ignore]]\nfield = \"app_name\"\nfile = \"gen.txt\"\n\
                 reason = \"built by a command\"\n\n\
                 [[remove]]\ndir = \"xtask\"\nreason = \"template only\"\n\n\
                 [[edit]]\nfile = \"Cargo.toml\"\nexpect = \"xa\"\ncommand = [\"sh\", \"fix.sh\"]\n\n\
                 [self_remove]\nenabled = false\nfiles = [\"linked/Cargo.toml\"]\n";
    let members = "members = [\"xa\", \"xtask\"]";
    let template = template_with_crates(["xtask", "xa"], members, rules, "");
    let outside = template.repo.with_file_name("outside");
    fs::create_dir(&outside).expect("mkdir");
    std::os::unix::fs::symlink(&outside, template.repo.join("linked")).expect("symlink");
    template.write("fix.sh", "true\n");
    template.write("made.txt", "nothing\n");
    template.write("gen.txt", "acmectl\n");
    template.commit();
    let out = template.verify(&[]);
    let written: Vec<_> = fs::read_dir(&outside).expect("read dir").collect();
    assert!(written.is_empty(), "{written:?}: {}", out.all());
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
}

/// A rule whose command writes these bytes.
#[cfg(unix)]
fn rule_that_writes(data: &[u8]) -> String {
    let octal: String = data.iter().map(|byte| format!("\\{byte:03o}")).collect();
    format!(
        "{OUT}command = ['sh', '-c', \"printf '{}' > out.txt\"]\n",
        octal.replace('\\', "\\\\")
    )
}

/// The new project may also have such a file as its committed text.
#[cfg(unix)]
#[test]
fn a_command_can_write_utf16_text() {
    let check = |committed: &[u8], data: &[u8]| {
        let template = Template::python(&[("out.txt", committed)]).rules(&rule_that_writes(data));
        template.commit();
        let verify = template.verify(&[]);
        assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
        let out = template.rebrand(&orbit(), &["--keep-press"]);
        assert_eq!(out.exit, Exit::Success, "{}", out.all());
        assert_eq!(fs::read(template.repo.join("out.txt")).expect("read"), data);
        let after = template.verify_as_new_project("janedev", "orbit-tools");
        assert_eq!(after.exit, Exit::Success, "{}", after.all());
    };
    let little = utf16("made\n", u16::to_le_bytes);
    let big = utf16("made\n", u16::to_be_bytes);
    std::thread::scope(|scope| {
        scope.spawn(|| check(b"old\n", &little));
        scope.spawn(|| check(b"old\n", &big));
        scope.spawn(|| check(&little, &little));
    });
}

/// `press verify` does not run the command, so only `press rebrand` can find the old name.
#[cfg(unix)]
#[test]
fn rebrand_finds_an_old_name_that_a_command_writes() {
    let text = "Run acmectl\n";
    std::thread::scope(|scope| {
        for data in [
            text.as_bytes().to_vec(),
            utf16(text, u16::to_le_bytes),
            utf16(text, u16::to_be_bytes),
        ] {
            scope.spawn(move || {
                let template =
                    Template::python(&[("out.txt", b"old\n")]).rules(&rule_that_writes(&data));
                template.commit();
                let verify = template.verify(&[]);
                assert_eq!(verify.exit, Exit::Success, "{}", verify.all());
                assert!(verify.stdout.contains("out.txt"), "{}", verify.all());
                let out = template.rebrand(&orbit(), &[]);
                assert_eq!(out.exit, Exit::Runtime, "{}", out.all());
                let cause = "output still carries source app_name 'acmectl'";
                assert!(out.all().contains(cause), "{}", out.all());
            });
        }
    });
}

/// The name `acmectl` is only in `tool.txt`, unless a rule deletes that, and in a generated file.
fn template_with_generated_name(rules: &str) -> Template {
    let template = Template::python(&[
        ("gen/app.txt", b"acmectl\n"),
        ("tool.txt", b"Run acmectl\n"),
        ("tool.new", b"clean\n"),
        ("gen.sh", b"cp made.txt gen/app.txt\n"),
        ("made.txt", b"nothing\n"),
    ])
    .rules(&format!(
        "[rules]\nextra_exclude_files = [\"gen/app.txt\"{}]\n\n\
         [[regenerate]]\nfile = \"gen/app.txt\"\ncommand = [\"sh\", \"gen.sh\"]\n\n\
         [[verify.ignore]]\nfield = \"app_name\"\nfile = \"gen/app.txt\"\n\
         reason = \"built by a command\"\n\n{rules}",
        if rules.contains("[[reset]]") {
            ", \"tool.txt\""
        } else {
            ""
        }
    ));
    template.write(
        "pyproject.toml",
        "[project]\nname = \"acme-widget\"\n\
         authors = [{ name = \"Ann Smith\", email = \"ann@example.com\" }]\n",
    );
    template.commit();
    template
}

/// `press verify` cannot know what the command writes, so it accepts the template.
#[test]
fn verify_warns_about_a_name_that_only_a_command_can_write() {
    let warning = "warning: the new project will have app_name only if a command writes it";
    let names = answers("orbit_tools", "orbit-tools", "quartzctl");
    let check = |rules: &str| {
        let template = template_with_generated_name(rules);
        let out = template.verify(&[]);
        assert_eq!(out.exit, Exit::Success, "{rules}: {}", out.all());
        assert_eq!(out.stderr.matches(warning).count(), 1, "{}", out.all());
        let json = template.verify(&["--json"]);
        assert_eq!(json.exit, Exit::Success, "{rules}: {}", json.all());
        let data: serde_json::Value = serde_json::from_str(&json.stdout).expect("JSON");
        let expected = serde_json::json!([
            {"field": "app_name", "value": "acmectl", "files": ["gen/app.txt"]}
        ]);
        assert_eq!(data["name_warnings"], expected, "{data}");

        let out = template.rebrand(&names, &[]);
        assert_eq!(out.exit, Exit::Runtime, "{rules}: {}", out.all());
    };
    let check = &check;
    std::thread::scope(|scope| {
        for rules in [
            "[self_remove]\nfiles = [\"tool.txt\"]\n",
            "[[remove]]\nfile = \"tool.txt\"\nreason = \"template only\"\n",
            "[[reset]]\nfile = \"tool.txt\"\nstub_file = \"tool.new\"\n",
        ] {
            scope.spawn(move || check(rules));
        }
    });
}

#[test]
fn verify_does_not_warn_about_a_name_that_stays() {
    let template = template_with_generated_name("");
    let out = template.verify(&["--json"]);
    assert_eq!(out.exit, Exit::Success, "{}", out.all());
    assert!(!out.stderr.contains("only if a command"), "{}", out.all());
    assert!(!out.stdout.contains("name_warnings"), "{}", out.all());
}

/// `press verify` cannot know the new names, so only `press rebrand` can refuse this path.
#[test]
fn a_listed_path_may_not_be_in_the_generated_folder_of_the_new_name() {
    let path = "generated/orbit_tools/notes.md";
    let folder = "[[regenerate]]\ndir = \"generated/{package_name}\"\n\
                  command = [\"git\", \"version\"]\n\
                  verify_exempt = true\nreason = \"built by a command\"\n\n";
    let check = |rule: &str| {
        let template = Template::python(&[(path, b"notes\n")]).rules(&format!("{folder}{rule}"));
        template.commit();
        let verify = template.verify(&[]);
        assert_eq!(verify.exit, Exit::Success, "{rule}: {}", verify.all());
        for extra in [["--keep-press"].as_slice(), &[]] {
            let out = template.rebrand(&orbit(), extra);
            assert_eq!(out.exit, Exit::Usage, "{rule}: {}", out.all());
            for text in [
                path,
                "nothing written",
                "the new package name orbit_tools",
                "choose another package name, or change one of these paths in press/press-rules.toml",
            ] {
                assert!(out.stderr.contains(text), "{rule}: {text}: {}", out.all());
            }
            assert_eq!(template.status(), "", "{rule}");
        }
    };
    let check = &check;
    std::thread::scope(|scope| {
        for rule in [
            format!("[self_remove]\nfiles = [\"{path}\"]\n"),
            format!("[[remove]]\nfile = \"{path}\"\nreason = \"template only\"\n"),
        ] {
            scope.spawn(move || check(&rule));
        }
    });
}
