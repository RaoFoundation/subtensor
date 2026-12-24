#!/usr/bin/env python3
"""Give finished bittensor-core distributions another version number.

The release candidate and the stable release of a train come from one commit.
Their files differ only in the version in the package metadata: the compiled
code is byte-identical. So the candidate is made from the stable files instead
of compiling them a second time.

Every file is checked against the wheel's RECORD first, and nothing but the
version, the name of the .dist-info directory and RECORD itself changes. The
SBOM stays, because it describes the same build.

Usage: relabel-core-dist.py <old version> <new version> <source dir> <output dir>
"""

from __future__ import annotations

import base64
import copy
import csv
import gzip
import hashlib
import io
import re
import sys
import tarfile
import zipfile
from pathlib import Path


def replace_version(text: bytes, pattern: str, old: str, new: str, where: str) -> bytes:
    """Replace the version in the one line that matches ``pattern``."""
    line = pattern.format(re.escape(old)).encode()
    text, count = re.subn(line, lambda m: m[0].replace(old.encode(), new.encode()), text, flags=re.M)
    if count != 1:
        raise SystemExit(f"{where}: expected one version line for {old}, found {count}")
    return text


def record_hash(data: bytes) -> str:
    return "sha256=" + base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()


def relabel_wheel(source: Path, target: Path, old: str, new: str) -> None:
    old_info, new_info = (f"bittensor_core-{version}.dist-info/" for version in (old, new))
    record_name = old_info + "RECORD"
    with zipfile.ZipFile(source) as wheel, zipfile.ZipFile(target, "w") as out:
        rows = list(csv.reader(io.StringIO(wheel.read(record_name).decode())))
        if sorted(row[0] for row in rows) != sorted(wheel.namelist()):
            raise SystemExit(f"{source.name}: RECORD does not list exactly the files in the wheel")
        recorded = {name: (digest, size) for name, digest, size in rows}
        written: dict[str, tuple[str, str]] = {}
        for member in wheel.infolist():
            name = member.filename
            if name == record_name:
                continue
            data = wheel.read(member)
            if recorded[name] != (record_hash(data), str(len(data))):
                raise SystemExit(f"{source.name}: {name} does not match RECORD")
            if name == old_info + "METADATA":
                data = replace_version(data, "^Version: {}$", old, new, f"{source.name}: METADATA")
            info = copy.copy(member)
            info.filename = name.replace(old_info, new_info, 1)
            out.writestr(info, data)
            written[name] = (record_hash(data), str(len(data)))
        written[record_name] = ("", "")
        record = io.StringIO()
        csv.writer(record, lineterminator="\n").writerows(
            (name.replace(old_info, new_info, 1), *written[name]) for name, *_ in rows
        )
        info = copy.copy(wheel.getinfo(record_name))
        info.filename = new_info + "RECORD"
        out.writestr(info, record.getvalue())


def relabel_sdist(source: Path, target: Path, old: str, new: str) -> None:
    old_root, new_root = (f"bittensor_core-{version}" for version in (old, new))
    versioned = {
        f"{old_root}/PKG-INFO": "^Version: {}$",
        f"{old_root}/pyproject.toml": '^version = "{}"$',
    }
    with (
        tarfile.open(source, "r:gz") as sdist,
        target.open("wb") as raw,
        gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=0) as packed,
        tarfile.open(fileobj=packed, mode="w", format=sdist.format) as out,
    ):
        for member in sdist:
            if member.name != old_root and not member.name.startswith(old_root + "/"):
                raise SystemExit(f"{source.name}: unexpected path {member.name}")
            content = sdist.extractfile(member) if member.isfile() else None
            if member.name in versioned:
                assert content is not None
                pattern = versioned.pop(member.name)
                data = replace_version(content.read(), pattern, old, new, f"{source.name}: {member.name}")
                member.size = len(data)
                content = io.BytesIO(data)
            member.name = new_root + member.name.removeprefix(old_root)
            out.addfile(member, content)
    if versioned:
        raise SystemExit(f"{source.name}: missing {', '.join(versioned)}")


def main() -> None:
    if len(sys.argv) != 5:
        raise SystemExit(__doc__)
    old, new = sys.argv[1:3]
    source, output = Path(sys.argv[3]), Path(sys.argv[4])
    wheels = sorted(source.glob("*.whl"))
    sdists = sorted(source.glob("*.tar.gz"))
    if not wheels or len(sdists) != 1:
        raise SystemExit(f"expected wheels and one source distribution in {source}")
    output.mkdir(parents=True)
    for path in [*wheels, *sdists]:
        prefix = f"bittensor_core-{old}" + ("-" if path.suffix == ".whl" else ".tar.gz")
        if not path.name.startswith(prefix):
            raise SystemExit(f"{path.name} is not a bittensor-core {old} distribution")
        target = output / path.name.replace(f"bittensor_core-{old}", f"bittensor_core-{new}", 1)
        (relabel_wheel if path.suffix == ".whl" else relabel_sdist)(path, target, old, new)
        print(target.name)


if __name__ == "__main__":
    main()
