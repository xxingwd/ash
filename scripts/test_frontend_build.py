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
        for name in [
            "index.html",
            "mermaid-frame.html",
            "vite.config.ts",
            "src/protocol.ts",
            "src/main.ts",
        ]:
            (self.web / name).write_text("fixture")
        self.active_dependency = self.web / "node_modules/active-vite-dependency"
        self.active_dependency.write_text("keep")
        self.output = root / "out"
        self.output.mkdir()
        self.frontend = self.output / "frontend/web"
        binaries = root / "bin"
        binaries.mkdir()
        npm = binaries / "npm"
        npm.write_text(
            """#!/usr/bin/env python3
import shutil, sys
from pathlib import Path
output = Path.cwd().parents[1]
if sys.argv[1] == 'ci':
    if (output / 'fail-ci').exists(): sys.exit(7)
    shutil.rmtree('node_modules', ignore_errors=True)
    Path('node_modules').mkdir()
    count = output / 'ci-count'
    count.write_text(str(int(count.read_text() if count.exists() else '0') + 1))
else:
    assert sys.argv[1:4] == ['run', 'build', '--'], sys.argv
    assert sys.argv[-1] == '--emptyOutDir', sys.argv
    if (output / 'fail-build').exists(): sys.exit(8)
    dist = Path(sys.argv[sys.argv.index('--outDir') + 1])
    assert dist.is_absolute(), dist
    dist.mkdir(exist_ok=True)
    (dist / 'index.html').write_text('built')
    assert Path('mermaid-frame.html').is_file()
    (dist / 'mermaid-frame.html').write_text('built mermaid frame')
    (dist / 'assets').mkdir(exist_ok=True)
    (dist / 'assets/language.js').write_text('lazy chunk')
    (dist / 'assets/inter.woff2').write_bytes(b'font')
    (dist / 'notifications.js').write_text('service worker')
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

    def test_stages_solid_client_and_embeds_lazy_assets_with_their_mime_types(self):
        self.build()
        self.assertEqual(
            (self.frontend / "src/protocol.ts").read_text(),
            "fixture",
        )
        assets = (self.output / "web_assets.rs").read_text()
        self.assertIn('("/index.html", "text/html; charset=utf-8",', assets)
        self.assertIn('("/assets/language.js", "text/javascript",', assets)
        self.assertIn('("/assets/inter.woff2", "font/woff2",', assets)
        self.assertIn('("/notifications.js", "text/javascript",', assets)
        self.assertIn('("/mermaid-frame.html", "text/html; charset=utf-8",', assets)

    def test_failed_build_retries_without_reinstalling_dependencies(self):
        failure = self.output / "fail-build"
        failure.touch()
        self.build(succeeds=False)
        self.assertFalse((self.output / "web_assets.rs").exists())
        failure.unlink()
        self.build()
        self.assertEqual((self.output / "ci-count").read_text(), "1")
        self.assertTrue((self.output / "web_assets.rs").is_file())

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

    def test_without_embedded_ui_needs_no_frontend_sources_or_npm(self):
        del self.environment["CARGO_FEATURE_EMBEDDED_UI"]
        shutil.rmtree(self.web)
        result = subprocess.run(
            [str(self.build_script)], env=self.environment, capture_output=True
        )
        self.assertEqual(result.returncode, 0, result.stderr.decode())
        self.assertEqual(
            (self.output / "web_assets.rs").read_text(),
            "pub(super) const ASSETS: &[(&str, &str, &[u8])] = &[];\n",
        )
        self.assertFalse(self.frontend.exists())
