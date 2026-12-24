"""Pin Lean sources for --seeds or --controls in a JSON manifest."""

import argparse
import hashlib
import json
from pathlib import Path


def manifest(root: Path, sources: list[Path], revision: str | None = None) -> str:
    files: dict[str, str] = {}
    root = root.resolve()
    for source in sources:
        if source.is_dir():
            paths = [p for p in source.iterdir() if p.is_file() and p.suffix == ".lean"]
            if not paths:
                raise ValueError(f"no .lean files in {source}")
        elif source.suffix == ".lean":
            paths = [source]
        else:
            raise ValueError(f"expected a .lean file or directory, got {source}")
        for path in paths:
            relative = path.resolve(strict=True).relative_to(root)
            files[relative.as_posix()] = hashlib.sha256(path.read_bytes()).hexdigest()
    data: dict[str, object] = {"files": files}
    if revision is not None:
        data["revision"] = revision
    return json.dumps(data, sort_keys=True, indent=2) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("sources", type=Path, nargs="+", help=".lean files or folders")
    parser.add_argument("--output", type=Path, required=True, help="manifest path")
    parser.add_argument("--revision", help="upstream revision, if known")
    args = parser.parse_args()
    if args.output.suffix != ".json":
        parser.error("the output must be a .json file")
    try:
        text = manifest(args.output.parent, args.sources, args.revision)
        args.output.write_text(text, encoding="utf-8")
    except (OSError, ValueError) as error:
        parser.error(str(error))
