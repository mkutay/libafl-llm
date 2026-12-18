"""Download and unpack a verified Lean Kernel Arena corpus (standard library only)."""

from __future__ import annotations

import argparse
import gzip
import hashlib
import io
import json
import re
import shutil
import tarfile
import time
from pathlib import Path, PurePosixPath
from typing import Any, NoReturn
from urllib.parse import urlparse
from urllib.request import HTTPRedirectHandler, Request, build_opener

DEFAULT_BASE = "https://arena.lean-lang.org/"
LIMIT = 64 * 1024 * 1024
EXPANDED_LIMIT = 256 * 1024 * 1024
FILE_LIMIT = 16 * 1024 * 1024
BUNDLE_TEST_LIMIT = 10 * 1024 * 1024
ROLES = {"accept": "seed", "reject": "negative_control", "either": "exploratory"}
BUCKETS = {"accept": "good", "reject": "bad", "either": "neither"}
CONTROLS = {
    "tutorial/002_badDef",
    "tutorial/009_forallSortBad",
    "tutorial/010_nonTypeType",
    "tutorial/012_nonPropThm",
    "tutorial/014_selfProof",
    "tutorial/019_tut06_bad01",
}


def info(data: bytes) -> dict[str, int | str]:
    return {"bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}


def safe_path(name: str) -> str:
    path = PurePosixPath(name)
    if (
        not name
        or len(name) > 4096
        or "\0" in name
        or "\\" in name
        or path.is_absolute()
        or any(part in ("", ".", "..") for part in name.split("/"))
    ):
        raise ValueError(f"invalid Arena relative path: {name!r}")
    return name


class HttpsRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urlparse(newurl).scheme != "https":
            raise ValueError("Arena download redirected outside HTTPS")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def download(url: str) -> tuple[bytes, dict[str, object]]:
    if urlparse(url).scheme != "https":
        raise ValueError("Arena downloads require HTTPS")
    started = int(time.time() * 1000)
    request = Request(url, headers={"User-Agent": "lean-kernel-fuzzing-arena-import/1"})
    with build_opener(HttpsRedirect()).open(request, timeout=60) as response:
        data = response.read(LIMIT + 1)
        final_url = response.geturl()
    if len(data) > LIMIT:
        raise ValueError("Arena download exceeds 64 MiB")
    return data, {
        "url": url,
        "final_url": final_url,
        "started_unix_ms": started,
        **info(data),
    }


def archive(data: bytes) -> dict[str, bytes]:
    if len(data) > LIMIT:
        raise ValueError("Arena archive exceeds 64 MiB")
    # Consume the complete gzip stream, including its trailer, before reading tar entries.
    with gzip.GzipFile(fileobj=io.BytesIO(data)) as gz:
        expanded = gz.read(EXPANDED_LIMIT + 1)
    if len(expanded) > EXPANDED_LIMIT:
        raise ValueError("Arena archive exceeds 256 MiB expanded")
    files, seen, total = {}, set(), 0
    with tarfile.open(fileobj=io.BytesIO(expanded), mode="r:") as tar:
        for number, member in enumerate(tar):
            if number >= 50_000:
                raise ValueError("too many Arena archive entries")
            name = safe_path(member.name.rstrip("/"))
            if name in seen:
                raise ValueError(f"duplicate Arena archive path: {name}")
            seen.add(name)
            if member.isdir():
                continue
            if not member.isfile():
                raise ValueError(
                    f"Arena archive links/special entries are unsupported: {name}"
                )
            total += member.size
            if member.size > FILE_LIMIT or total > EXPANDED_LIMIT:
                raise ValueError("Arena archive exceeds extraction limits")
            extracted = tar.extractfile(member)
            if extracted is None:
                raise ValueError(f"could not read Arena archive entry: {name}")
            with extracted:
                contents = extracted.read()
            if len(contents) != member.size:
                raise ValueError("truncated Arena archive entry")
            files[name] = contents
    return files


def reject_nonfinite(value: str) -> NoReturn:
    raise ValueError(f"invalid JSON constant: {value}")


def unsigned(value: object) -> bool:
    return type(value) is int and 0 <= value < 2**64


def export_info(data: bytes) -> dict[str, Any]:
    names, axioms, header, error = {0: ""}, [], None, None
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        return {"metadata": None, "axioms": [], "parse_error": "invalid UTF-8"}
    lines = text.split("\n")
    if lines[-1] == "":
        lines.pop()
    for number, line in enumerate(lines, 1):
        line = line.removesuffix("\r")
        try:
            row = json.loads(line, parse_constant=reject_nonfinite)
        except ValueError:
            error = f"invalid export JSON at line {number}"
            break
        if number == 1:
            header = row.get("meta") if isinstance(row, dict) else None
        if not isinstance(row, dict):
            continue
        if unsigned(row.get("in")):
            part = row.get("str", row.get("num", {}))
            if isinstance(part, dict):
                prefix_id = part.get("pre")
                prefix = (
                    names.get(prefix_id)
                    if isinstance(prefix_id, int) and unsigned(prefix_id)
                    else None
                )
                tail = part.get("str")
                if not isinstance(tail, str):
                    tail = part.get("i")
                if prefix is not None and (isinstance(tail, str) or unsigned(tail)):
                    names[row["in"]] = f"{prefix}.{tail}" if prefix else str(tail)
        if "axiom" in row:
            axiom = row["axiom"]
            name_id = axiom.get("name") if isinstance(axiom, dict) else None
            name = (
                names.get(name_id)
                if isinstance(name_id, int) and unsigned(name_id)
                else None
            )
            axioms.append({"name": name, "record": axiom})
    if header is None and error is None:
        error = "missing initial export metadata"
    return {"metadata": header, "axioms": axioms, "parse_error": error}


def write_manifests(
    directory: Path, revision: str, cases: list[dict[str, Any]]
) -> None:
    seeds, controls = {}, {}
    for case in cases:
        name = case["name"]
        if case["seed_candidate"]:
            seeds[f"{name}.ndjson"] = case["upstream"]["sha256"]
        if name in CONTROLS and case["input"] and case["expected_original"] == "reject":
            controls[f"{name}.ndjson"] = case["upstream"]["sha256"]
    if not seeds or len(controls) != len(CONTROLS):
        raise ValueError("missing seeds or negative controls")
    for filename, files in (("seeds.json", seeds), ("controls.json", controls)):
        (directory / filename).write_text(
            json.dumps({"revision": revision, "files": files}, indent=2, sort_keys=True)
            + "\n",
            encoding="utf-8",
        )


def create_corpus(
    results: bytes,
    tests_archive: bytes,
    source_archive: bytes,
    output: Path | str,
    revision: str | None = None,
    receipts: dict[str, Any] | None = None,
) -> dict[str, int]:
    """Materialize verified inputs, source and manifests; never execute upstream scripts."""
    if any(len(blob) > LIMIT for blob in (results, tests_archive, source_archive)):
        raise ValueError("Arena artifact exceeds 64 MiB")
    upstream = json.loads(results, parse_constant=reject_nonfinite)
    actual_revision = upstream["meta"].get("git_revision")
    if not isinstance(actual_revision, str) or not re.fullmatch(
        r"[0-9a-f]{40}", actual_revision
    ):
        raise ValueError("Arena metadata must contain a full lowercase Git revision")
    if revision is not None and actual_revision != revision:
        raise ValueError(f"Arena revision changed: metadata names {actual_revision}")
    upstream_tests = upstream["tests"]
    if not upstream_tests:
        raise ValueError("Arena metadata has no tests")
    by_name = {}
    for case in upstream_tests:
        name = safe_path(case["name"])
        if (
            name in by_name
            or case["outcome"] not in ROLES
            or not unsigned(case["size"])
            or not isinstance(case["sha256"], str)
            or not re.fullmatch(r"[0-9a-f]{64}", case["sha256"])
        ):
            raise ValueError(f"invalid Arena metadata for {name}")
        by_name[name] = case
    prefix = f"lean-kernel-arena-{actual_revision}/"
    source = {}
    for name, data in archive(source_archive).items():
        if not name.startswith(prefix):
            raise ValueError("Arena source archive does not match metadata revision")
        source[safe_path(name[len(prefix) :])] = data
    if "README.md" not in source:
        raise ValueError("Arena source snapshot has no README.md")
    available = {}
    for path, data in archive(tests_archive).items():
        bucket, separator, name = path.partition("/")
        if not separator or not name.endswith(".ndjson"):
            raise ValueError(f"invalid Arena bundle path: {path}")
        name = name.removesuffix(".ndjson")
        case = by_name.get(name)
        if case is None:
            raise ValueError(f"bundle export absent from Arena metadata: {name}")
        if bucket != BUCKETS[case["outcome"]]:
            raise ValueError(f"Arena bundle outcome mismatch: {name}")
        if info(data) != {"bytes": case["size"], "sha256": case["sha256"]}:
            raise ValueError(f"Arena export hash/size mismatch: {name}")
        available[name] = data
    source_exports = {}
    for path, data in sorted(source.items()):
        if path.endswith(".ndjson"):
            source_exports.setdefault(info(data)["sha256"], (path, data))
    cases, inputs = [], {}
    for name, case in sorted(by_name.items()):
        availability, source_path, data = "not_distributed", None, None
        if name in available:
            availability, data = "published_bundle", available[name]
        elif case["sha256"] in source_exports:
            source_path, data = source_exports[case["sha256"]]
            if len(data) != case["size"]:
                raise ValueError("source export size differs from Arena metadata")
            availability = "source_snapshot"
        elif case["size"] > BUNDLE_TEST_LIMIT:
            availability = "omitted_large"
        input_path = f"inputs/{name}.ndjson" if data is not None else None
        details = export_info(data) if data is not None else None
        eligible = (
            case["outcome"] == "accept"
            and details is not None
            and details["parse_error"] is None
            and isinstance(details["metadata"], dict)
            and isinstance(details["metadata"].get("format"), dict)
            and details["metadata"]["format"].get("version") == "3.1.0"
            and not details["axioms"]
        )
        if data is not None:
            inputs[f"{name}.ndjson"] = data
        cases.append(
            {
                "name": name,
                "expected_original": case["outcome"],
                "mutant_expected": None,
                "role": ROLES[case["outcome"]],
                "availability": availability,
                "input": input_path,
                "source_export": source_path,
                "seed_candidate": eligible,
                "export": details,
                "upstream": case,
            }
        )
    if not inputs:
        raise ValueError("no verified Arena exports available")
    artifacts = {
        "results.json": info(results),
        "tests.tar.gz": info(tests_archive),
        "source.tar.gz": info(source_archive),
    }
    corpus = {
        "schema": "arena-corpus-v1",
        "arena_revision": actual_revision,
        "upstream_meta": upstream["meta"],
        "artifacts": artifacts,
        "source_files": {path: info(data) for path, data in sorted(source.items())},
        "tests": cases,
    }
    provenance = {
        "schema": "arena-acquisition-v2",
        "materialized_unix_ms": int(time.time() * 1000),
        "downloader_sha256": info(Path(__file__).read_bytes())["sha256"],
        "downloads": receipts,
        "artifacts": artifacts,
    }
    output = Path(output)
    output.mkdir(parents=False, exist_ok=False)
    try:
        for tree, files in (("source", source), ("inputs", inputs)):
            (output / tree).mkdir()
            for name, data in files.items():
                path = output / tree / name
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
        write_manifests(output / "inputs", actual_revision, cases)
        for name, value in (
            ("corpus.json", corpus),
            ("provenance.json", provenance),
        ):
            (output / name).write_text(
                json.dumps(value, indent=2, sort_keys=True, ensure_ascii=False),
                encoding="utf-8",
            )
    except BaseException:
        shutil.rmtree(output)
        raise
    return {
        "catalog_tests": len(cases),
        "available_tests": len(inputs),
        "seed_candidates": sum(case["seed_candidate"] for case in cases),
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--output",
        type=Path,
        default=Path(__file__).parent / "corpus",
        help="new output directory (default: arena/corpus)",
    )
    parser.add_argument(
        "--base-url",
        default=DEFAULT_BASE,
        help="HTTPS directory with results.json and lean-arena-tests.tar.gz",
    )
    parser.add_argument("--revision", help="require this full Arena Git revision")
    args = parser.parse_args()
    parsed = urlparse(args.base_url)
    if (
        parsed.scheme != "https"
        or not parsed.netloc
        or parsed.query
        or parsed.fragment
        or (
            args.revision is not None
            and not re.fullmatch(r"[0-9a-f]{40}", args.revision)
        )
    ):
        parser.error(
            "base URL must be an HTTPS directory and revision a full lowercase Git SHA"
        )
    if args.output.exists():
        parser.error(f"output already exists: {args.output}")
    base = args.base_url.rstrip("/") + "/"
    results, results_receipt = download(base + "results.json")
    revision = json.loads(results, parse_constant=reject_nonfinite)["meta"][
        "git_revision"
    ]
    if not isinstance(revision, str) or not re.fullmatch(r"[0-9a-f]{40}", revision):
        raise ValueError("Arena metadata must contain a full lowercase Git revision")
    if args.revision is not None and revision != args.revision:
        raise ValueError(f"Arena revision changed: metadata names {revision}")
    tests, tests_receipt = download(base + "lean-arena-tests.tar.gz")
    source, source_receipt = download(
        f"https://codeload.github.com/leanprover/lean-kernel-arena/tar.gz/{revision}"
    )
    receipts = {
        "results": results_receipt,
        "tests": tests_receipt,
        "source": source_receipt,
    }
    summary = create_corpus(
        results, tests, source, args.output, args.revision, receipts
    )
    print(
        f"{summary['available_tests']} of {summary['catalog_tests']} Arena exports; "
        f"{summary['seed_candidates']} seed candidates"
    )


if __name__ == "__main__":
    main()
