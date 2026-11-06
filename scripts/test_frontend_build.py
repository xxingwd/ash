"""Exercise the real Cargo build script without downloading frontend dependencies."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest


@unittest.skipUnless(os.name == "posix" and shutil.which("rustc"), "requires POSIX and rustc")
class FrontendBuildTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.compiler_dir = tempfile.TemporaryDirectory(prefix="ash-build-script-")
        cls.build_script = Path(cls.compiler_dir.name) / "build-script"
        source = Path(__file__).resolve().parents[1] / "crates/ash-web/build.rs"
        subprocess.run(
            ["rustc", "--edition=2021", str(source), "-o", str(cls.build_script)],
            check=True,
            capture_output=True,
        )

    @classmethod
    def tearDownClass(cls):
        cls.compiler_dir.cleanup()

    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="ash-build-test-")
        self.addCleanup(temporary.cleanup)
        root = Path(temporary.name)
        self.manifest = root / "crates/ash-web"
        self.manifest.mkdir(parents=True)
        self.web = root / "web"
        for directory in ["src", "public", "node_modules"]:
            (self.web / directory).mkdir(parents=True)
        for name in ["package.json", "package-lock.json", "tsconfig.json"]:
            (self.web / name).write_text("{}")
        for name in ["index.html", "vite.config.ts", "src/main.ts"]:
            (self.web / name).write_text("fixture")
        self.active_dependency = self.web / "node_modules/active-vite-dependency"
        self.active_dependency.write_text("keep")
        self.output = root / "out"
        self.output.mkdir()
        self.frontend = self.output / "frontend"
        binaries = root / "bin"
        binaries.mkdir()
        npm = binaries / "npm"
        npm.write_text(
            """#!/usr/bin/env python3
import shutil, sys
from pathlib import Path
if sys.argv[1] == 'ci':
    if Path('../fail-ci').exists(): sys.exit(7)
    shutil.rmtree('node_modules', ignore_errors=True)
    Path('node_modules').mkdir()
    count = Path('../ci-count')
    count.write_text(str(int(count.read_text() if count.exists() else '0') + 1))
else:
    dist = Path(sys.argv[sys.argv.index('--outDir') + 1])
    dist.mkdir(exist_ok=True)
    (dist / 'index.html').write_text('built')
"""
        )
        npm.chmod(0o755)
        self.environment = {
            **os.environ,
            "CARGO_FEATURE_EMBEDDED_UI": "1",
            "CARGO_MANIFEST_DIR": str(self.manifest),
            "OUT_DIR": str(self.output),
            "PATH": str(binaries) + os.pathsep + os.environ["PATH"],
        }

    def build(self, succeeds=True):
        result = subprocess.run(
            [str(self.build_script)], env=self.environment, capture_output=True
        )
        self.assertEqual(result.returncode == 0, succeeds, result.stderr.decode())
        self.assertEqual(self.active_dependency.read_text(), "keep")

    def test_installs_only_in_cargo_output_and_retries_failed_lockfile_changes(self):
        self.build()
        self.build()
        count = self.output / "ci-count"
        self.assertEqual(count.read_text(), "1")
        (self.web / "package-lock.json").write_text('{"version":2}')
        self.build()
        self.assertEqual(count.read_text(), "2")
        stamp = self.frontend / "node_modules/.ash-dependencies"
        accepted = stamp.read_bytes()
        (self.web / "package-lock.json").write_text('{"version":3}')
        failure = self.output / "fail-ci"
        failure.touch()
        self.build(succeeds=False)
        self.assertEqual(stamp.read_bytes(), accepted)
        failure.unlink()
        self.build()
        self.assertEqual(count.read_text(), "3")

    def test_source_refresh_drops_deleted_files_and_preserves_dependency_installation(self):
        old = self.web / "src/deleted.ts"
        old.write_text("old")
        self.build()
        old.unlink()
        (self.web / "src/main.ts").write_text("changed")
        self.build()
        self.assertFalse((self.frontend / "src/deleted.ts").exists())
        self.assertEqual((self.frontend / "src/main.ts").read_text(), "changed")
        self.assertEqual((self.output / "ci-count").read_text(), "1")
