"""Copy verified Lean Kernel Arena exports and write the two input manifests."""

from __future__ import annotations

import argparse
import gzip
import io
import json
import re
import shutil
import tarfile
from collections.abc import Iterator
from hashlib import sha256
from pathlib import Path
from typing import NoReturn
from urllib.parse import urlparse
from urllib.request import HTTPRedirectHandler, build_opener

MIB = 1024 * 1024
BUCKETS = {"accept": "good", "reject": "bad"}
CONTROLS = {
    "tutorial/002_badDef",
    "tutorial/009_forallSortBad",
    "tutorial/010_nonTypeType",
    "tutorial/012_nonPropThm",
    "tutorial/014_selfProof",
    "tutorial/019_tut06_bad01",
}
STANDARD_AXIOMS = {("propext",), ("Quot", "sound"), ("Classical", "choice")}


class HttpsRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urlparse(newurl).scheme != "https":
            raise ValueError("Arena download redirected outside HTTPS")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def download(url: str) -> bytes:
    with build_opener(HttpsRedirect()).open(url, timeout=60) as response:
        data = response.read(64 * MIB + 1)
    if len(data) > 64 * MIB:
        raise ValueError(f"download exceeds 64 MiB: {url}")
    return data


def exports(bundle: bytes) -> Iterator[tuple[str, str, bytes]]:
    # Bound decompression before tar parsing. Never extract archive paths directly.
    with gzip.GzipFile(fileobj=io.BytesIO(bundle)) as gz:
        data = gz.read(256 * MIB + 1)
    if len(data) > 256 * MIB:
        raise ValueError("expanded bundle exceeds 256 MiB")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:") as archive:
        seen = set()
        total = 0
        for index, member in enumerate(archive):
            path = member.name
            parts = path.split("/")
            if (
                index >= 50_000
                or len(path) > 4096
                or "\\" in path
                or any(part in ("", ".", "..") for part in parts)
                or path in seen
            ):
                raise ValueError(f"invalid or duplicate bundle path: {path!r}")
            seen.add(path)
            if member.isdir():
                continue
            bucket, _, file = path.partition("/")
            total += member.size
            if (
                not member.isfile()
                or not file.endswith(".ndjson")
                or not 0 <= member.size <= 16 * MIB
                or total > 256 * MIB
            ):
                raise ValueError(f"invalid bundle entry: {path}")
            stream = archive.extractfile(member)
            if stream is None:
                raise ValueError(f"cannot read {path}")
            with stream:
                yield bucket, file, stream.read()


def reject_nonfinite(value: str) -> NoReturn:
    raise ValueError(f"invalid JSON constant: {value}")


def candidate(data: bytes) -> bool:
    """Read only enough of an accepted export to check format and axioms: no
    axioms but Lean's standard ones, which every configured checker permits."""
    rows = (
        json.loads(line, parse_constant=reject_nonfinite) for line in io.BytesIO(data)
    )
    names: dict[int, tuple[str | int, ...]] = {0: ()}
    try:
        if next(rows)["meta"]["format"]["version"] != "3.1.0":
            return False
        for row in rows:
            if not isinstance(row, dict):
                return False
            if "in" in row:
                step = row["str"] if "str" in row else row["num"]
                part = step["str"] if "str" in row else step["i"]
                names[row["in"]] = (*names[step["pre"]], part)
            elif "axiom" in row and names[row["axiom"]["name"]] not in STANDARD_AXIOMS:
                return False
        return True
    except (KeyError, TypeError, ValueError, StopIteration):
        return False


def write_json(path: Path, value: object) -> None:
    path.write_text(
        json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )


def create_corpus(
    results: bytes, bundle: bytes, output: Path, revision: str | None = None
) -> None:
    metadata = json.loads(results, parse_constant=reject_nonfinite)
    actual = metadata["meta"]["git_revision"]
    if not re.fullmatch(r"[0-9a-f]{40}", actual) or (
        revision is not None and revision != actual
    ):
        raise ValueError(f"unexpected Arena revision: {actual}")
    cases = {case["name"]: case for case in metadata["tests"]}
    if len(cases) != len(metadata["tests"]):
        raise ValueError("duplicate Arena test name")

    seeds, controls, outcomes = {}, {}, {}
    inputs = output / "inputs"
    output.mkdir(parents=True)
    try:
        inputs.mkdir()
        for bucket, file, data in exports(bundle):
            name = file.removesuffix(".ndjson")
            case = cases.get(name)
            if case is None or BUCKETS.get(case["outcome"]) != bucket:
                raise ValueError(f"unknown export or wrong outcome: {name}")
            digest = sha256(data).hexdigest()
            if (
                type(case["size"]) is not int
                or len(data) != case["size"]
                or digest != case["sha256"]
            ):
                raise ValueError(f"size or SHA-256 mismatch: {name}")
            path = inputs / file
            path.parent.mkdir(parents=True, exist_ok=True)
            with path.open("xb") as target:
                target.write(data)
            outcomes[file] = case["outcome"]
            if bucket == "good" and candidate(data):
                seeds[file] = digest
            if bucket == "bad" and name in CONTROLS:
                controls[file] = digest
        if not seeds or len(controls) != len(CONTROLS):
            raise ValueError("missing seeds or negative controls")
        for filename, files in (("seeds.json", seeds), ("controls.json", controls)):
            write_json(inputs / filename, {"revision": actual, "files": files})
        write_json(
            output / "provenance.json",
            {
                "revision": actual,
                "results_sha256": sha256(results).hexdigest(),
                "bundle_sha256": sha256(bundle).hexdigest(),
                "original_outcomes": outcomes,
            },
        )
    except BaseException:
        shutil.rmtree(output)
        raise
    print(
        f"{actual}: {len(outcomes)} exports, {len(seeds)} candidates, {len(controls)} controls"
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, required=True, help="new directory")
    parser.add_argument("--revision", help="require this full Arena Git revision")
    parser.add_argument("--base-url", default="https://arena.lean-lang.org/")
    args = parser.parse_args()
    base = args.base_url.rstrip("/") + "/"
    url = urlparse(base)
    if url.scheme != "https" or not url.netloc or url.query or url.fragment:
        parser.error("base URL must be an HTTPS directory")
    if args.output.exists():
        parser.error(f"output already exists: {args.output}")
    results = download(base + "results.json")
    bundle = download(base + "lean-arena-tests.tar.gz")
    create_corpus(results, bundle, args.output, args.revision)


if __name__ == "__main__":
    main()
