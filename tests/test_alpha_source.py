"""Exercise the public source boundary without a Git index or installed app."""

import os
from pathlib import Path
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = Path("scripts/alpha-source.files")
SCRIPT = Path("scripts/alpha-source")


def run(root, *args, success=True):
    result = subprocess.run([root / SCRIPT, *args], cwd=root.parent, capture_output=True)
    if (result.returncode == 0) != success:
        raise AssertionError((result.args, result.returncode, result.stderr))
    return result.stdout


class Source(unittest.TestCase):
    def setUp(self):
        stage = tempfile.TemporaryDirectory()
        self.addCleanup(stage.cleanup)
        self.base = Path(stage.name).resolve()
        self.tree = self.base / "first export"
        run(ROOT, "export", self.tree)

    def test_round_trip(self):
        paths = run(ROOT, "list").decode().splitlines()
        self.assertEqual(paths, sorted(set(paths)))
        self.assertEqual([p for p in paths if p.startswith("apple-session/")], [])
        for path in ("scratch-test", "benchmarks/data", "experiments/demo",
                     ".t3-local", "src/extra.rs", "launcher/target/file"):
            extra = self.tree / path
            extra.parent.mkdir(parents=True, exist_ok=True)
            extra.write_text("unlisted")
        self.assertEqual(run(self.tree, "list", "-0"), ("\0".join(paths) + "\0").encode())
        again = self.base / "second export"
        run(self.tree, "export", again)
        files = sorted(p.relative_to(again).as_posix() for p in again.rglob("*") if p.is_file())
        self.assertEqual(files, paths)
        for name in files:
            self.assertEqual((ROOT / name).read_bytes(), (again / name).read_bytes(), name)
            mode = 0o755 if (ROOT / name).stat().st_mode & 0o100 else 0o644
            self.assertEqual((again / name).stat().st_mode & 0o777, mode, name)

    def test_unsafe_sources_and_destinations(self):
        existing = self.base / "existing"
        existing.mkdir()
        marker = existing / "marker"
        marker.touch()
        run(self.tree, "export", existing, success=False)
        self.assertTrue(marker.exists())
        run(self.tree, "export", self.tree / "nested", success=False)
        linked = self.tree / "docs"
        linked.rename(self.base / "outside")
        linked.symlink_to(self.base / "outside", target_is_directory=True)
        destination = self.base / "should not exist"
        run(self.tree, "export", destination, success=False)
        self.assertFalse(destination.exists())

    def test_invalid_manifest(self):
        manifest = self.tree / MANIFEST
        for entry in ("", "../first export/README.md", str(self.tree / "README.md"),
                      "missing", "./README.md", "README.md\nREADME.md", "README.md\nLICENSE"):
            with self.subTest(entry=entry):
                manifest.write_text(entry + "\n")
                run(self.tree, "list", success=False)
        manifest.unlink()
        manifest.symlink_to(ROOT / MANIFEST)
        run(self.tree, "list", success=False)

    def test_local_links(self):
        files = set(run(self.tree, "list").decode().splitlines())
        for guide in self.tree.rglob("*.md"):
            for link in re.findall(r"\]\(([^)\s]+)\)", guide.read_text()):
                target, _, anchor = link.partition("#")
                if ":" in target:
                    continue
                path = os.path.normpath(guide.parent.relative_to(self.tree) / (target or guide.name))
                self.assertTrue(path in files, f"{guide.name} links to missing {link}")
                if anchor and path.endswith(".md"):
                    headings = re.findall(r"^#{1,6} (.+)$", (self.tree / path).read_text(), re.M)
                    slugs = {re.sub(r"[^\w -]", "", h.lower()).replace(" ", "-") for h in headings}
                    self.assertIn(anchor, slugs, f"{guide.name} links to missing {link}")


if __name__ == "__main__":
    unittest.main()
