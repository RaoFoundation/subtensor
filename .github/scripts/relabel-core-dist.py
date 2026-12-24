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

from release_archive import (
    MAX_MEMBER,
    MAX_TOTAL,
    PRERELEASE_VERSION_RE,
    STABLE_VERSION_RE,
    ArchiveEntryLimitError,
    ArchiveSizeLimitError,
    _iter_validated_tar,
    open_bounded_zip,
    read_bounded,
)

MAX_WHEEL_ARCHIVE_BYTES = MAX_TOTAL
MAX_WHEEL_MEMBER_BYTES = 256 * 1024 * 1024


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
    try:
        with open_bounded_zip(source, max_archive_bytes=MAX_WHEEL_ARCHIVE_BYTES) as wheel, zipfile.ZipFile(target, "w") as out:
            if record_name not in wheel.namelist():
                raise SystemExit(f"{source.name}: missing {record_name}")
            with wheel.open(record_name) as rec_fh:
                rec_bytes = read_bounded(rec_fh, MAX_MEMBER, label=f"{source.name}:{record_name}")
            rows = list(csv.reader(io.StringIO(rec_bytes.decode("utf-8"))))
            if sorted(row[0] for row in rows) != sorted(wheel.namelist()):
                raise SystemExit(f"{source.name}: RECORD does not list exactly the files in the wheel")
            recorded = {name: (digest, size) for name, digest, size in rows}
            written: dict[str, tuple[str, str]] = {}
            total_bytes = 0
            for member in wheel.infolist():
                name = member.filename
                if name == record_name:
                    continue
                if member.is_dir():
                    raise SystemExit(f"{source.name}: unexpected directory entry {name}")
                with wheel.open(member) as fh:
                    data = read_bounded(fh, MAX_WHEEL_MEMBER_BYTES, label=f"{source.name}:{name}")
                total_bytes += len(data)
                if total_bytes > MAX_TOTAL:
                    raise SystemExit(f"{source.name}: uncompressed wheel exceeds {MAX_TOTAL} bytes")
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
    except (ArchiveEntryLimitError, ArchiveSizeLimitError, ValueError, zipfile.BadZipFile) as err:
        raise SystemExit(f"{source.name}: {err}") from err


def relabel_sdist(source: Path, target: Path, old: str, new: str) -> None:
    old_root, new_root = (f"bittensor_core-{version}" for version in (old, new))
    versioned = {
        f"{old_root}/PKG-INFO": "^Version: {}$",
        f"{old_root}/pyproject.toml": '^version = "{}"$',
    }
    try:
        with (
            tarfile.open(source, "r:gz") as sdist,
            target.open("wb") as raw,
            gzip.GzipFile(filename="", fileobj=raw, mode="wb", mtime=0) as packed,
            tarfile.open(fileobj=packed, mode="w", format=sdist.format) as out,
        ):
            for member, rel in _iter_validated_tar(
                sdist,
                source.name,
                expected_root=old_root,
                max_member=MAX_MEMBER,
                max_total=MAX_TOTAL,
                reject_basenames=(),
            ):
                if rel != old_root and not rel.startswith(old_root + "/"):
                    raise SystemExit(f"{source.name}: unexpected path {member.name}")
                content: io.IOBase | None = None
                if member.isfile():
                    extracted = sdist.extractfile(member)
                    assert extracted is not None
                    data = read_bounded(extracted, MAX_MEMBER, label=f"{source.name}:{rel}")
                    if rel in versioned:
                        pattern = versioned.pop(rel)
                        data = replace_version(data, pattern, old, new, f"{source.name}: {rel}")
                    member = copy.copy(member)
                    member.size = len(data)
                    content = io.BytesIO(data)
                else:
                    member = copy.copy(member)
                member.name = new_root + rel.removeprefix(old_root)
                out.addfile(member, content)
    except (ArchiveEntryLimitError, ArchiveSizeLimitError, ValueError, tarfile.TarError, OSError) as err:
        raise SystemExit(f"{source.name}: {err}") from err
    if versioned:
        raise SystemExit(f"{source.name}: missing {', '.join(versioned)}")


def main() -> None:
    if len(sys.argv) != 5:
        raise SystemExit(__doc__)
    old, new = sys.argv[1:3]
    if STABLE_VERSION_RE.fullmatch(old) is None:
        raise SystemExit(f"old version must be stable X.Y.Z: {old!r}")
    if PRERELEASE_VERSION_RE.fullmatch(new) is None:
        raise SystemExit(f"new version must be a valid PEP 440 release/prerelease: {new!r}")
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
