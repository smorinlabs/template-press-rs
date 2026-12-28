"""Zero-dependency Tier-1 unit tests for ``scripts/test_changed.py``.

Runs in under a second via Python 3.11+ standard library only:
    python3 -B -m unittest discover -s scripts -p 'test_test_changed.py' -v

Uses synthetic ``example-*`` fixture package names with zero repository
identity literals so this suite passes both here and in stamped children.
"""

from __future__ import annotations

import io
import json
import os
import subprocess
import sys
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

SCRIPTS_DIR = Path(__file__).resolve().parent
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import test_changed  # noqa: E402


def _fake_workspace_metadata(root: Path) -> dict[str, object]:
    """Build a 3-crate library-first Cargo metadata fixture (core -> root -> cli)."""
    r = root.resolve()
    return {
        "workspace_root": str(r),
        "workspace_members": [
            "example-app 0.1.0 (path+file:///root)",
            "example-core 0.1.0 (path+file:///core)",
            "example-cli 0.1.0 (path+file:///cli)",
        ],
        "workspace_default_members": [
            "example-app 0.1.0 (path+file:///root)",
            "example-core 0.1.0 (path+file:///core)",
            "example-cli 0.1.0 (path+file:///cli)",
        ],
        "packages": [
            {
                "id": "example-app 0.1.0 (path+file:///root)",
                "name": "example-app",
                "manifest_path": str(r / "Cargo.toml"),
                "dependencies": [{"name": "example-core", "kind": None}],
            },
            {
                "id": "example-core 0.1.0 (path+file:///core)",
                "name": "example-core",
                "manifest_path": str(r / "crates/core/Cargo.toml"),
                "dependencies": [],
            },
            {
                "id": "example-cli 0.1.0 (path+file:///cli)",
                "name": "example-cli",
                "manifest_path": str(r / "crates/cli/Cargo.toml"),
                "dependencies": [{"name": "example-app", "kind": None}],
            },
        ],
    }


def _git(cwd: Path, *args: str) -> str:
    proc = subprocess.run(
        [
            "git",
            "-c",
            "user.name=Test User",
            "-c",
            "user.email=test@example.invalid",
            "-c",
            "commit.gpgSign=false",
            "-c",
            "tag.gpgSign=false",
            "-c",
            "core.hooksPath=/dev/null",
            *args,
        ],
        cwd=cwd,
        capture_output=True,
        text=True,
        check=True,
    )
    return proc.stdout.strip()


def _init_repo(root: Path) -> None:
    _git(root, "init", "-q", "-b", "main")
    for rel, content in [
        ("Cargo.toml", "[workspace]\nmembers = [\"crates/core\", \"crates/cli\"]\n"),
        ("README.md", "# Example\n"),
        ("PORTING.md", "# Porting\n"),
        ("lefthook.yml", "pre-commit:\n  jobs: []\n"),
        ("pyproject.toml", "[project]\nname = \"example\"\n"),
        ("src/lib.rs", "pub fn root() {}\n"),
        ("crates/core/Cargo.toml", "[package]\nname = \"example-core\"\n"),
        ("crates/core/src/lib.rs", "pub fn core() {}\n"),
        ("crates/cli/Cargo.toml", "[package]\nname = \"example-cli\"\n"),
        ("crates/cli/src/lib.rs", "pub fn cli() {}\n"),
    ]:
        path = root / rel
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(content, encoding="utf-8")
    _git(root, "add", "-A")
    _git(root, "commit", "-q", "-m", "chore: initial")


class ClassificationSpec(unittest.TestCase):
    """Verify reverse-DAG, tests/-only optimization, contract routing, and fail-closed rules."""

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.root = Path(self._tmp.name).resolve()
        self.graph = test_changed.parse_workspace_metadata(_fake_workspace_metadata(self.root))

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def test_leaf_cli_edit_selects_only_cli(self) -> None:
        plan = test_changed.classify_changes("wt", ["crates/cli/src/exit.rs"], None, self.graph)
        self.assertEqual(plan.mode, "targeted")
        self.assertEqual(plan.packages, ["example-cli"])
        self.assertFalse(plan.run_contracts)
        self.assertFalse(plan.include_workspace_edges)
        cmd = test_changed.build_nextest_command(plan)
        assert cmd is not None
        self.assertIn("--workspace", cmd)
        self.assertIn("--profile", cmd)
        self.assertIn("tdd", cmd)
        self.assertIn("--no-tests=pass", cmd)
        self.assertIn("(package(=example-cli))", cmd)

    def test_root_src_edit_fans_out_to_root_and_cli_skipping_core(self) -> None:
        plan = test_changed.classify_changes("wt", ["src/lib.rs"], None, self.graph)
        self.assertEqual(plan.mode, "targeted")
        self.assertEqual(plan.packages, ["example-app", "example-cli"])
        self.assertFalse(plan.run_contracts)
        self.assertTrue(plan.include_workspace_edges)
        cmd = test_changed.build_nextest_command(plan)
        assert cmd is not None
        filter_expr = cmd[cmd.index("-E") + 1]
        self.assertIn("package(=example-app)", filter_expr)
        self.assertIn("package(=example-cli)", filter_expr)
        self.assertNotIn("package(=example-core)", filter_expr)
        self.assertIn("build_output_contract", filter_expr)
        self.assertNotIn("workspace_edges", filter_expr)

    def test_core_src_edit_fans_out_to_all_crates_and_keeps_workspace_edges(self) -> None:
        plan = test_changed.classify_changes("wt", ["crates/core/src/metadata.rs"], None, self.graph)
        self.assertEqual(plan.mode, "targeted")
        self.assertEqual(plan.packages, ["example-app", "example-cli", "example-core"])
        self.assertFalse(plan.run_contracts)
        self.assertTrue(plan.include_workspace_edges)
        cmd = test_changed.build_nextest_command(plan)
        assert cmd is not None
        filter_expr = cmd[cmd.index("-E") + 1]
        self.assertIn("package(=example-core)", filter_expr)
        self.assertIn("justfile_contract", filter_expr)
        self.assertIn("build_output_contract", filter_expr)
        # workspace_edges stays included when core/root Rust sources change.
        self.assertNotIn("workspace_edges", filter_expr)

    def test_core_tests_only_skips_reverse_dependents(self) -> None:
        plan = test_changed.classify_changes(
            "wt", ["crates/core/tests/new_unit.rs"], None, self.graph
        )
        self.assertEqual(plan.mode, "targeted")
        self.assertEqual(plan.packages, ["example-core"])
        self.assertFalse(plan.run_contracts)
        self.assertFalse(plan.include_workspace_edges)
        cmd = test_changed.build_nextest_command(plan)
        assert cmd is not None
        self.assertEqual(cmd[cmd.index("-E") + 1], "(package(=example-core))")

    def test_root_code_test_only_skips_cli_and_all_contracts(self) -> None:
        plan = test_changed.classify_changes("wt", ["tests/error_contract.rs"], None, self.graph)
        self.assertEqual(plan.mode, "targeted")
        self.assertEqual(plan.packages, ["example-app"])
        self.assertFalse(plan.run_contracts)
        self.assertFalse(plan.include_workspace_edges)
        cmd = test_changed.build_nextest_command(plan)
        assert cmd is not None
        filter_expr = cmd[cmd.index("-E") + 1]
        self.assertNotIn("package(=example-cli)", filter_expr)
        self.assertIn("workspace_edges", filter_expr)
        self.assertIn("build_output_contract", filter_expr)

    def test_contract_test_file_and_non_rs_inputs_route_to_ci_contracts(self) -> None:
        contract_paths = (
            "tests/build_output_contract.rs",
            "tests/repo_hygiene.rs",
            "lefthook.yml",
            "Justfile",
            "docs/SUMMARY.md",
            "press/press-rules.toml",
            ".github/workflows/ci.yml",
            "pyproject.toml",
            "npm/template-press/package.json",
            "npm/README.md",
            "release-please-config.json",
            ".release-please-manifest.json",
            "AGENTS.md",
            "CLAUDE.md",
            "EXAMPLECLI.md",
            "LICENSE",
            "LICENSE-MIT",
        )
        for rel in contract_paths:
            plan = test_changed.classify_changes("wt", [rel], None, self.graph)
            self.assertEqual(plan.mode, "targeted", rel)
            self.assertEqual(plan.packages, [], rel)
            self.assertTrue(plan.run_contracts, rel)
            cmd = test_changed.build_nextest_command(plan)
            assert cmd is not None
            filter_expr = cmd[cmd.index("-E") + 1]
            self.assertIn("package(=example-app)", filter_expr)
            self.assertIn("build_output_contract", filter_expr)
            self.assertIn("repo_hygiene", filter_expr)
            self.assertIn("release_contract", filter_expr)
            self.assertIn("workspace_edges", filter_expr)

    def test_member_license_routes_to_workspace_edges(self) -> None:
        plan = test_changed.classify_changes("wt", ["crates/core/LICENSE"], None, self.graph)
        self.assertEqual(plan.mode, "targeted")
        self.assertEqual(plan.packages, [])
        self.assertFalse(plan.run_contracts)
        self.assertTrue(plan.include_workspace_edges)
        cmd = test_changed.build_nextest_command(plan)
        assert cmd is not None
        self.assertEqual(
            cmd[cmd.index("-E") + 1],
            "(package(=example-app) & binary(=workspace_edges))",
        )

    def test_docs_only_exits_without_nextest(self) -> None:
        docs_files = [
            "README.md",
            "PORTING.md",
            "CHANGELOG.md",
            "PROJECTS.md",
            "projects/P01.md",
            "crates/core/README.md",
        ]
        plan = test_changed.classify_changes("wt", docs_files, None, self.graph)
        self.assertEqual(plan.mode, "docs_only")
        self.assertEqual(plan.packages, [])
        self.assertIsNone(test_changed.build_nextest_command(plan))
        self.assertIn("exit 0", test_changed.format_rationale(plan))
        self.assertFalse(test_changed.is_pure_docs_path("docs/SUMMARY.md"))
        self.assertFalse(test_changed.is_pure_docs_path("npm/README.md"))
        self.assertFalse(test_changed.is_pure_docs_path("AGENTS.md"))

    def test_global_config_and_unknown_files_fail_closed(self) -> None:
        for rel in (
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".config/nextest.toml",
            ".cargo/audit.toml",
            "mystery.bin",
        ):
            plan = test_changed.classify_changes("wt", [rel], None, self.graph)
            self.assertEqual(plan.mode, "full_workspace", rel)
            self.assertEqual(plan.packages, ["example-app", "example-cli", "example-core"])
            cmd = test_changed.build_nextest_command(plan)
            assert cmd is not None
            self.assertNotIn("-E", cmd)

    def test_member_manifest_edit_includes_workspace_edges(self) -> None:
        plan = test_changed.classify_changes("wt", ["crates/cli/Cargo.toml"], None, self.graph)
        self.assertEqual(plan.mode, "targeted")
        self.assertEqual(plan.packages, ["example-cli"])
        self.assertTrue(plan.include_workspace_edges)
        cmd = test_changed.build_nextest_command(plan)
        assert cmd is not None
        filter_expr = cmd[cmd.index("-E") + 1]
        self.assertIn("binary(=workspace_edges)", filter_expr)


class GitScopeAndEdgeCasesSpec(unittest.TestCase):
    """Verify staged, unstaged, untracked, deleted, renames, detached/unborn HEAD, and fallbacks."""

    def test_staged_unstaged_untracked_deleted_and_no_renames(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            _init_repo(repo)

            (repo / "crates/cli/src/lib.rs").write_text(
                "pub fn cli() { let _ = 1; }\n", encoding="utf-8"
            )
            (repo / "crates/core/src/lib.rs").write_text(
                "pub fn core() { let _ = 1; }\n", encoding="utf-8"
            )
            _git(repo, "add", "crates/core/src/lib.rs")
            (repo / "crates/cli/tests").mkdir(parents=True, exist_ok=True)
            (repo / "crates/cli/tests/brand_new.rs").write_text("// new\n", encoding="utf-8")
            (repo / "PORTING.md").unlink()
            (repo / "README.md").rename(repo / "README_MOVED.md")
            _git(repo, "add", "-A", "README.md", "README_MOVED.md")

            scope, files, fallback = test_changed.collect_changed_files(repo)
            self.assertIsNone(fallback)
            self.assertIn("worktree", scope)
            self.assertIn("crates/cli/src/lib.rs", files)
            self.assertIn("crates/core/src/lib.rs", files)
            self.assertIn("crates/cli/tests/brand_new.rs", files)
            self.assertIn("PORTING.md", files)
            self.assertIn("README.md", files)
            self.assertIn("README_MOVED.md", files)

    def test_clean_tree_fallback_chain_and_detached_head(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bare = root / "remote.git"
            repo = root / "repo"
            bare.mkdir()
            repo.mkdir()
            _git(bare, "init", "-q", "--bare", "-b", "main")
            _init_repo(repo)
            _git(repo, "remote", "add", "origin", str(bare))
            _git(repo, "push", "-q", "-u", "origin", "main")
            _git(repo, "remote", "set-head", "origin", "main")

            _git(repo, "checkout", "-q", "-b", "feat/work")
            (repo / "crates/cli/src/lib.rs").write_text(
                "pub fn cli() { let _ = 2; }\n", encoding="utf-8"
            )
            _git(repo, "add", "crates/cli/src/lib.rs")
            _git(repo, "commit", "-q", "-m", "feat: cli")

            scope, files, fallback = test_changed.collect_changed_files(repo)
            self.assertIsNone(fallback)
            self.assertIn("refs/remotes/origin/HEAD", scope)
            self.assertEqual(files, ["crates/cli/src/lib.rs"])

            _git(repo, "checkout", "-q", "--detach", "HEAD")
            scope2, files2, fallback2 = test_changed.collect_changed_files(repo)
            self.assertIsNone(fallback2)
            self.assertIn("clean-tree", scope2)
            self.assertEqual(files2, ["crates/cli/src/lib.rs"])

            _, files3, fallback3 = test_changed.collect_changed_files(repo, explicit_base="main")
            self.assertIsNone(fallback3)
            self.assertEqual(files3, ["crates/cli/src/lib.rs"])

            _, _, fallback4 = test_changed.collect_changed_files(
                repo, explicit_base="does-not-exist"
            )
            self.assertIsNotNone(fallback4)
            assert fallback4 is not None
            self.assertIn("full workspace fallback", fallback4)

    def test_unborn_head_missing_base_and_unrelated_history_fail_closed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            unborn = Path(tmp) / "unborn"
            unborn.mkdir()
            _git(unborn, "init", "-q", "-b", "main")
            scope_u, _, fallback_u = test_changed.collect_changed_files(unborn)
            self.assertEqual(scope_u, "unborn-HEAD")
            self.assertIsNotNone(fallback_u)

            repo = Path(tmp) / "repo"
            repo.mkdir()
            _git(repo, "init", "-q", "-b", "custom-only")
            (repo / "README.md").write_text("# hi\n", encoding="utf-8")
            _git(repo, "add", "README.md")
            _git(repo, "commit", "-q", "-m", "chore: init")

            _, _, fallback = test_changed.collect_changed_files(repo)
            self.assertIsNotNone(fallback)

            _git(repo, "checkout", "-q", "--orphan", "main")
            (repo / "README.md").write_text("# orphan\n", encoding="utf-8")
            _git(repo, "add", "README.md")
            _git(repo, "commit", "-q", "-m", "chore: orphan")
            _git(repo, "checkout", "-q", "custom-only")

            _, _, fallback_mb = test_changed.collect_changed_files(repo)
            self.assertIsNotNone(fallback_mb)
            assert fallback_mb is not None
            self.assertIn("no merge-base", fallback_mb)


class CliAndPrepushSpec(unittest.TestCase):
    """Verify decoupled --list-packages/--json output and --prepush fast-skip behavior."""

    def test_list_packages_json_and_dry_run_modes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            _init_repo(repo)
            (repo / "crates/core/src/lib.rs").write_text(
                "pub fn core() { let _ = 9; }\n", encoding="utf-8"
            )
            graph = test_changed.parse_workspace_metadata(_fake_workspace_metadata(repo))

            with mock.patch.object(test_changed, "load_workspace_graph", return_value=graph):
                buf = io.StringIO()
                with redirect_stdout(buf):
                    rc = test_changed.main(["--list-packages"], repo_root=repo)
                self.assertEqual(rc, 0)
                self.assertEqual(
                    buf.getvalue().splitlines(),
                    ["example-app", "example-cli", "example-core"],
                )

                buf_json = io.StringIO()
                with redirect_stdout(buf_json):
                    rc2 = test_changed.main(["--json"], repo_root=repo)
                self.assertEqual(rc2, 0)
                payload = json.loads(buf_json.getvalue())
                self.assertEqual(payload["mode"], "targeted")
                self.assertEqual(
                    payload["packages"],
                    ["example-app", "example-cli", "example-core"],
                )
                self.assertTrue(payload["include_workspace_edges"])
                self.assertIsInstance(payload["command"], list)

                buf_dry = io.StringIO()
                with redirect_stdout(buf_dry):
                    rc3 = test_changed.main(["--dry-run"], repo_root=repo)
                self.assertEqual(rc3, 0)
                self.assertIn("[test-changed] dry-run command:", buf_dry.getvalue())

    def test_prepush_docs_skip_deletion_skip_contract_and_code_modes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bare = root / "remote.git"
            repo = root / "repo"
            bare.mkdir()
            repo.mkdir()
            _git(bare, "init", "-q", "--bare", "-b", "main")
            _init_repo(repo)
            _git(repo, "remote", "add", "origin", str(bare))
            _git(repo, "push", "-q", "-u", "origin", "main")
            base_oid = _git(repo, "rev-parse", "HEAD")

            # 1. Pure docs commit (README.md + PORTING.md) -> fast-skip, zero subprocess call.
            _git(repo, "checkout", "-q", "-b", "docs-only")
            (repo / "README.md").write_text("# Updated docs\n", encoding="utf-8")
            (repo / "PORTING.md").write_text("# Updated porting\n", encoding="utf-8")
            _git(repo, "add", "README.md", "PORTING.md")
            _git(repo, "commit", "-q", "-m", "docs: update readme and porting")
            docs_oid = _git(repo, "rev-parse", "HEAD")

            stdin_docs = f"refs/heads/docs-only {docs_oid} refs/heads/docs-only {'0' * 40}\n"
            with (
                mock.patch("sys.stdin", io.StringIO(stdin_docs)),
                mock.patch.object(subprocess, "call") as mock_call,
            ):
                buf = io.StringIO()
                with redirect_stdout(buf):
                    rc = test_changed.main(
                        ["--prepush", "--remote", "origin", "--mode", "1"], repo_root=repo
                    )
                self.assertEqual(rc, 0)
                mock_call.assert_not_called()
                self.assertIn("strictly docs-only", buf.getvalue())

            # 2. Branch deletion -> fast-skip, zero subprocess call.
            stdin_del = f"(delete) {'0' * 40} refs/heads/old {base_oid}\n"
            with (
                mock.patch("sys.stdin", io.StringIO(stdin_del)),
                mock.patch.object(subprocess, "call") as mock_call,
            ):
                buf_del = io.StringIO()
                with redirect_stdout(buf_del):
                    rc = test_changed.main(
                        ["--prepush", "--remote", "origin", "--mode", "1"], repo_root=repo
                    )
                self.assertEqual(rc, 0)
                mock_call.assert_not_called()
                self.assertIn("deleting remote ref(s)", buf_del.getvalue())

            # 3. Contract packaging edit (pyproject.toml) -> NOT docs-only, runs test-prepush.
            _git(repo, "checkout", "-q", "-b", "pkg-change", "main")
            (repo / "pyproject.toml").write_text(
                "[project]\nname = \"example\"\n# comment\n", encoding="utf-8"
            )
            _git(repo, "add", "pyproject.toml")
            _git(repo, "commit", "-q", "-m", "chore: update pyproject")
            pkg_oid = _git(repo, "rev-parse", "HEAD")
            stdin_pkg = f"refs/heads/pkg-change {pkg_oid} refs/heads/pkg-change {'0' * 40}\n"
            with (
                mock.patch("sys.stdin", io.StringIO(stdin_pkg)),
                mock.patch.dict(
                    os.environ,
                    {"GIT_DIR": str(repo / ".git"), "GIT_WORK_TREE": str(repo)},
                ),
                mock.patch.object(subprocess, "call", return_value=0) as mock_call,
            ):
                buf_pkg = io.StringIO()
                with redirect_stdout(buf_pkg):
                    rc = test_changed.main(
                        ["--prepush", "--remote", "origin", "--mode", "1"], repo_root=repo
                    )
                self.assertEqual(rc, 0)
                mock_call.assert_called_once()
                call_args, call_kwargs = mock_call.call_args
                self.assertEqual(call_args, (["just", "test-prepush"],))
                self.assertEqual(call_kwargs["cwd"], repo.resolve())
                self.assertNotIn("GIT_DIR", call_kwargs["env"])
                self.assertNotIn("GIT_WORK_TREE", call_kwargs["env"])
                self.assertIn("just test-prepush", buf_pkg.getvalue())

            # 4. Code commit -> default mode invokes `just test-prepush`, full invokes `just test`.
            _git(repo, "checkout", "-q", "-b", "code-change", "main")
            (repo / "crates/cli/src/lib.rs").write_text(
                "pub fn cli() { let _ = 42; }\n", encoding="utf-8"
            )
            _git(repo, "add", "crates/cli/src/lib.rs")
            _git(repo, "commit", "-q", "-m", "feat: cli tweak")
            code_oid = _git(repo, "rev-parse", "HEAD")
            stdin_code = f"refs/heads/code-change {code_oid} refs/heads/code-change {'0' * 40}\n"

            for mode, expected_recipe in (("1", "test-prepush"), ("full", "test")):
                with (
                    mock.patch("sys.stdin", io.StringIO(stdin_code)),
                    mock.patch.dict(os.environ, {"GIT_DIR": str(repo / ".git")}),
                    mock.patch.object(subprocess, "call", return_value=0) as mock_call,
                ):
                    buf = io.StringIO()
                    with redirect_stdout(buf):
                        rc = test_changed.main(
                            ["--prepush", "--remote", "origin", "--mode", mode], repo_root=repo
                        )
                    self.assertEqual(rc, 0)
                    mock_call.assert_called_once()
                    call_args, call_kwargs = mock_call.call_args
                    self.assertEqual(call_args, (["just", expected_recipe],))
                    self.assertEqual(call_kwargs["cwd"], repo.resolve())
                    self.assertNotIn("GIT_DIR", call_kwargs["env"])

    def test_scrubbed_test_env_strips_git_local_env_vars(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            repo.mkdir()
            _init_repo(repo)
            leaked = {
                "GIT_DIR": str(repo / ".git"),
                "GIT_WORK_TREE": str(repo),
                "GIT_INDEX_FILE": str(repo / ".git/index"),
                "GIT_PREFIX": "crates/cli/",
                "GIT_COMMON_DIR": str(repo / ".git"),
                "TIA_PRESERVE_ME": "keep",
            }
            with mock.patch.dict(os.environ, leaked):
                cleaned = test_changed.scrubbed_test_env(repo)
            for key in ("GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX", "GIT_COMMON_DIR"):
                self.assertNotIn(key, cleaned)
            self.assertEqual(cleaned.get("TIA_PRESERVE_ME"), "keep")


if __name__ == "__main__":
    unittest.main()
