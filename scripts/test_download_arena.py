"""Offline checks for the Arena importer."""

import io
import json
import tarfile
import tempfile
import unittest
from hashlib import sha256
from pathlib import Path

from download_arena import CONTROLS, candidate, create_corpus, exports

HEADER = b'{"meta":{"format":{"version":"3.1.0"}}}\n'
DATA = HEADER + b'{"ie":0,"sort":0}\n'


def bundle(*paths: str, link: bool = False) -> bytes:
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w:gz") as archive:
        for path in paths:
            member = tarfile.TarInfo(path)
            if link:
                member.type = tarfile.SYMTYPE
                member.linkname = "other"
            else:
                member.size = len(DATA)
            archive.addfile(member, io.BytesIO(DATA))
    return buffer.getvalue()


class ImportTests(unittest.TestCase):
    def test_selection(self):
        names = DATA + b'{"in":1,"str":{"pre":0,"str":"Quot"}}\n'
        names += b'{"in":2,"str":{"pre":1,"str":"sound"}}\n'
        names += b'{"in":3,"str":{"pre":0,"str":"Quot.sound"}}\n'
        names += b'{"in":4,"num":{"pre":1,"i":7}}\n'
        axiom = b'{"axiom":{"isUnsafe":false,"levelParams":[],"name":%d,"type":0}}'
        self.assertTrue(candidate(DATA))
        self.assertTrue(candidate(names + axiom % 2))
        for data in (
            names + axiom % 1,
            names + axiom % 3,
            names + axiom % 4,
            names + axiom % 5,
            DATA + b'{"axiom":{}}',
            DATA + b"[]",
            DATA + b"{",
            DATA.replace(b"3.1", b"3.2"),
        ):
            self.assertFalse(candidate(data))

    def test_archive_paths(self):
        path = "good/a.ndjson"
        for data in (
            bundle("good/../a.ndjson"),
            bundle(path, path),
            bundle(path, link=True),
        ):
            with self.assertRaises(ValueError):
                list(exports(data))

    def test_verified_copy_and_failed_import_cleanup(self):
        digest = sha256(DATA).hexdigest()
        cases = [
            {
                "name": name,
                "outcome": "reject" if name in CONTROLS else "accept",
                "size": len(DATA),
                "sha256": digest,
            }
            for name in ["a", *CONTROLS]
        ]
        metadata = {"meta": {"git_revision": "a" * 40}, "tests": cases}
        results = json.dumps(metadata).encode()
        files = ["good/a.ndjson", *(f"bad/{c}.ndjson" for c in CONTROLS)]
        data = bundle(*files)
        with tempfile.TemporaryDirectory() as tmp:
            output = Path(tmp) / "corpus"
            with self.assertRaises(ValueError):
                create_corpus(results, data, output, revision="b" * 40)
            cases[0]["sha256"] = "0" * 64
            for info, archive in (
                (json.dumps(metadata).encode(), data),
                (results, bundle(*files[:-1])),
                (results, bundle("bad/a.ndjson", *files[1:])),
            ):
                with self.assertRaises(ValueError):
                    create_corpus(info, archive, output)
                self.assertFalse(output.exists())
            create_corpus(results, data, output)
            with self.assertRaises(FileExistsError):
                create_corpus(results, data, output)
            self.assertEqual((output / "inputs/a.ndjson").read_bytes(), DATA)
            seeds = json.loads((output / "inputs/seeds.json").read_bytes())
            self.assertEqual(seeds["files"], {"a.ndjson": digest})
