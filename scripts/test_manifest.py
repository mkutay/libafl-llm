import hashlib
import json
import tempfile
import unittest
from pathlib import Path

from manifest import manifest


class ManifestTests(unittest.TestCase):
    def test_reproduces_the_bundled_manifests(self) -> None:
        root = Path(__file__).resolve().parents[1] / "seeds"
        controls, tests = root / "controls", root / "lean-tests"
        groups = [
            d for d in root.iterdir() if d.is_dir() and d not in (controls, tests)
        ]
        for name, sources in [
            ("seeds", groups),
            ("controls", [controls]),
            ("lean-tests", [tests]),
        ]:
            expected = (root / f"{name}.json").read_text()
            revision = json.loads(expected)["revision"]
            self.assertEqual(manifest(root, sources, revision), expected)

    def test_custom_sources_pin_exact_bytes_without_a_revision(self) -> None:
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        group = root / "group"
        group.mkdir()
        (group / "nested.lean").mkdir()
        (group / "notes").write_text("ignored")
        (group / "a.lean").write_bytes(b"def a := 1\r\n")
        single = root / "b.lean"
        single.write_bytes(b"def b := 2")
        files = {
            "group/a.lean": hashlib.sha256(b"def a := 1\r\n").hexdigest(),
            "b.lean": hashlib.sha256(b"def b := 2").hexdigest(),
        }
        self.assertEqual(json.loads(manifest(root, [group, single])), {"files": files})

    def test_rejects_empty_directories_and_paths_outside_the_manifest(self) -> None:
        root = Path(self.enterContext(tempfile.TemporaryDirectory()))
        empty = root / "empty"
        empty.mkdir()
        outside = root / "outside.lean"
        outside.touch()
        for source in [empty, outside, root / "other.txt"]:
            with self.assertRaises(ValueError):
                manifest(empty, [source])
