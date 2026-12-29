#!/usr/bin/env python3
"""Pack an extension's program for one kind of machine (#3095).

    pack_extension.py <extension folder> <built program> <target> <out folder>

The folder is one under extensions/, whose extension.toml names the program's
path in the archive. Writes to the out folder:

  ext-<id>-<version>-<target>.tar.xz   what croft unpacks (ext_payload.rs)
  ext-<id>-<version>-<target>.sha256   its sum, as sha256sum writes it

The same program always gives the same archive: no dates, owners or file
modes of the machine that packed it get in.

    pack_extension.py --index <base URL> <folder of archives>

prints the `payloads` of every extension in the folder for the signed index:
for each id, its version and each target's url, size and sha256.
"""

from __future__ import annotations

import hashlib
import io
import json
import lzma
import re
import sys
import tarfile
import tomllib
from pathlib import Path, PurePosixPath

ARCHIVE = re.compile(r"ext-(?P<id>[a-z0-9-]+)-(?P<version>\d+\.\d+\.\d+)-(?P<target>[a-z0-9_]+-[a-z0-9_-]+)\.tar\.xz")


class PackError(Exception):
    pass


def pack(folder: Path, program: Path, target: str, out: Path) -> Path:
    manifest = tomllib.loads((folder / "extension.toml").read_text())
    if manifest["id"] != folder.name:
        raise PackError(f"{folder} holds the extension {manifest['id']!r}")
    inside = PurePosixPath(manifest["runtime"]["program"])
    if inside.is_absolute() or ".." in inside.parts:
        raise PackError(f"the program's path leaves the archive: {inside}")
    name = f"ext-{manifest['id']}-{manifest['version']}-{target}.tar.xz"
    if not ARCHIVE.fullmatch(name):
        raise PackError(f"not a name the index can be made from: {name}")

    tar_bytes = io.BytesIO()
    with tarfile.open(fileobj=tar_bytes, mode="w", format=tarfile.USTAR_FORMAT) as tar:
        for path, source, mode in (
            (str(inside), program, 0o755),
            ("LICENSE", Path(__file__).resolve().parents[1] / "LICENSE", 0o644),
        ):
            body = source.read_bytes()
            entry = tarfile.TarInfo(path)
            entry.size, entry.mode = len(body), mode
            tar.addfile(entry, io.BytesIO(body))
    packed = lzma.compress(tar_bytes.getvalue(), preset=9)
    out.mkdir(parents=True, exist_ok=True)
    archive = out / name
    archive.write_bytes(packed)
    digest = hashlib.sha256(packed).hexdigest()
    archive.with_name(name.removesuffix(".tar.xz") + ".sha256").write_text(f"{digest}  {name}\n")
    return archive


def index(base: str, folder: Path) -> dict:
    found: dict = {}
    for archive in sorted(folder.glob("ext-*.tar.xz")):
        m = ARCHIVE.fullmatch(archive.name)
        if not m:
            raise PackError(f"not an extension's archive: {archive.name}")
        row = found.setdefault(m["id"], {"version": m["version"], "payloads": {}})
        if row["version"] != m["version"]:
            raise PackError(f"two versions of {m['id']}: {row['version']} and {m['version']}")
        body = archive.read_bytes()
        row["payloads"][m["target"]] = {
            "url": f"{base.rstrip('/')}/{archive.name}",
            "size": len(body),
            "sha256": hashlib.sha256(body).hexdigest(),
        }
    return found


def main(args: list[str]) -> int:
    try:
        match args:
            case ["--index", base, folder]:
                print(json.dumps(index(base, Path(folder)), indent=2, sort_keys=True))
            case [folder, program, target, out] if not folder.startswith("-"):
                print(pack(Path(folder), Path(program), target, Path(out)))
            case _:
                print(__doc__, file=sys.stderr)
                return 2
    except (PackError, OSError, KeyError, tomllib.TOMLDecodeError) as e:
        print(f"pack_extension: {e!r}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
