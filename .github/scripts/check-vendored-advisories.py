#!/usr/bin/env python3
"""Check vendored crates for published security advisories.

Checks every package in the root Cargo.lock (registry, git and path) against
OSV (RustSec and the GitHub global advisory database). Crates under vendor/
(including the vendor/polkadot-sdk and vendor/frontier workspaces) that appear
in Cargo.lock with the same name and version are also checked against:

  * published repository security advisories of the crate's upstream GitHub
    repository (catches advisories that never reached the global databases),
  * crates.io, for versions that were yanked (reported as warnings).

The repository advisories already fetched are also matched against the other
locked packages by package name. cargo audit covers only RustSec; this check
adds GitHub advisories through OSV and upstream repositories.

Advisories already accepted by cargo audit are read from
.github/workflows/cargo-audit.yml and .cargo/audit.toml. Informational RustSec
advisories are warnings, matching cargo audit's default policy.

Usage: check-vendored-advisories.py [--root DIR] [--ignore FILE]

Exit status: 0 = no advisory findings, 1 = advisory findings, 2 = a source or input failed
(never treated as a pass). Requires Python 3.11+ (tomllib) and no packages.
GITHUB_TOKEN, when set, authenticates the GitHub API requests.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shlex
import sys
import time
import tomllib
import urllib.error
import urllib.parse
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass, field
from pathlib import Path

USER_AGENT = "subtensor-vendored-advisory-check (https://github.com/RaoFoundation/subtensor)"
GITHUB_API = "https://api.github.com"
OSV_API = "https://api.osv.dev"
CRATES_API = "https://crates.io/api/v1"
CRATES_WORKERS = 12
DEFAULT_IGNORE = ".github/vendored-advisory-ignores.toml"
RUST_ECOSYSTEMS = {"rust", "cargo", "crates.io"}


class SourceError(Exception):
    """A data source could not be read; the check must fail."""


# --------------------------------------------------------------------------
# HTTP
# --------------------------------------------------------------------------

class HttpError(SourceError):
    def __init__(self, url: str, status: int | None, msg: str):
        super().__init__(f"{url}: {msg}")
        self.status = status


class HttpError(SourceError):
    def __init__(self, url: str, status: int | None, msg: str):
        super().__init__(f"{url}: {msg}")
        self.status = status


def http(url: str, *, data: bytes | None = None, headers: dict | None = None,
         allow_404: bool = False, retries: int = 4):
    """Return (status, parsed JSON or None, response headers)."""
    hdrs = {"User-Agent": USER_AGENT, "Accept": "application/json"}
    hdrs.update(headers or {})
    last, status = None, None
    for attempt in range(retries):
        req = urllib.request.Request(url, data=data, headers=hdrs,
                                     method="POST" if data is not None else "GET")
        delay = 2 * (attempt + 1)
        try:
            with urllib.request.urlopen(req, timeout=30) as resp:
                body = resp.read()
                return resp.status, (json.loads(body) if body else None), resp.headers
        except urllib.error.HTTPError as e:
            status = e.code
            if e.code == 404 and allow_404:
                return 404, None, e.headers
            last = f"HTTP {e.code}"
            # Retry rate limits and server errors; other 4xx fail immediately.
            if e.code not in (403, 429) and e.code < 500:
                break
            ra = e.headers.get("Retry-After")
            if ra and ra.isdigit():
                delay = min(int(ra), 60)
            elif e.code in (403, 429):
                delay = 5 * (attempt + 1)
        except (urllib.error.URLError, TimeoutError, ConnectionError, json.JSONDecodeError) as e:
            status = None
            last = f"{type(e).__name__}: {e}"
        if attempt + 1 < retries:
            time.sleep(delay)
    raise HttpError(url, status, last)


# --------------------------------------------------------------------------
# Semver
# --------------------------------------------------------------------------

_NUM = r"(?:0|[1-9]\d*|\d+)"
_VER_RE = re.compile(
    rf"^v?({_NUM})(?:\.({_NUM}))?(?:\.({_NUM}))?"
    r"(?:-([0-9A-Za-z.-]+))?(?:\+([0-9A-Za-z.-]+))?$"
)


@dataclass(frozen=True)
class Version:
    core: tuple
    pre: tuple
    text: str

    def _key(self):
        # A prerelease sorts before the same release.
        pre_key = tuple((0, int(p), "") if p.isdigit() else (1, 0, p) for p in self.pre)
        return self.core, (0, pre_key) if self.pre else (1, ())

    def __lt__(self, other): return self._key() < other._key()
    def __le__(self, other): return self._key() <= other._key()
    def __gt__(self, other): return self._key() > other._key()
    def __ge__(self, other): return self._key() >= other._key()
    def __eq__(self, other): return isinstance(other, Version) and self._key() == other._key()
    def __hash__(self): return hash(self._key())


def parse_version(text: str) -> Version | None:
    m = _VER_RE.match(text.strip())
    if not m:
        return None
    core = tuple(int(x) if x is not None else 0 for x in m.group(1, 2, 3))
    pre = tuple(m.group(4).split(".")) if m.group(4) else ()
    return Version(core, pre, text.strip())


class UnparsedRange(Exception):
    pass


_VERSION_TOKEN = r"v?\d[0-9A-Za-z.\-+]*"


def _ver(tok: str) -> Version:
    v = parse_version(tok)
    if v is None:
        raise UnparsedRange(tok)
    return v


def _matches_clause(version: Version, clause: str) -> bool:
    """One OR-clause: comma-separated constraints (AND), '..'/'...' ranges, lists."""
    clause = clause.strip()
    if clause in ("", "*", "all", "all versions"):
        return True
    # Drop a leading package name, e.g. "hickory-proto 0.3.1 .. 0.26.0".
    clause = re.sub(r"^[A-Za-z][A-Za-z0-9_-]*\s+(?=v?\d)", "", clause)
    clause = re.sub(r"\s+and\s+", ", ", clause)

    m = re.fullmatch(rf"({_VERSION_TOKEN})\s*(\.\.\.|\.\.)\s*({_VERSION_TOKEN})", clause)
    if m:
        lo, hi = _ver(m.group(1)), _ver(m.group(3))
        # Ruby/Cargo-style: '..' includes the end, '...' excludes it.
        return version >= lo and (version <= hi if m.group(2) == ".." else version < hi)

    parts = [p.strip() for p in clause.split(",")]
    if any(not p for p in parts):
        raise UnparsedRange(clause)
    # A comma list of bare versions is a list of exact versions (OR).
    if len(parts) > 1 and all(re.fullmatch(rf"(?:==|=)?\s*{_VERSION_TOKEN}", p) for p in parts):
        return any(version == _ver(re.sub(r"^(==|=)\s*", "", p)) for p in parts)

    matched = True
    for part in parts:
        plus = part.endswith("+")
        if plus:
            part = part[:-1].strip()
        m = re.fullmatch(rf"(>=|<=|==|=|>|<|\^|~)?\s*({_VERSION_TOKEN})", part)
        if not m:
            raise UnparsedRange(part)
        op, bound = m.group(1) or "=", _ver(m.group(2))
        if plus:  # "1.2.3+": this version and later
            op = ">="
        if op in ("=", "=="):
            ok = version == bound
        elif op == ">=":
            ok = version >= bound
        elif op == ">":
            ok = version > bound
        elif op == "<=":
            ok = version <= bound
        elif op == "<":
            ok = version < bound
        elif op == "^":
            ok = version >= bound and version < _caret_upper(bound)
        else:  # "~"
            ok = version >= bound and version < Version((bound.core[0], bound.core[1] + 1, 0), (), "")
        if not ok:
            matched = False
    return matched


def _caret_upper(b: Version) -> Version:
    major, minor, patch = b.core
    if major:
        return Version((major + 1, 0, 0), (), "")
    if minor:
        return Version((0, minor + 1, 0), (), "")
    return Version((0, 0, patch + 1), (), "")


def range_matches(version: str, vrange: str | None) -> bool:
    """True if version is inside a GitHub vulnerable_version_range.

    '||' separates alternatives. Raises UnparsedRange if the range cannot be
    interpreted, so callers can fail loudly instead of silently passing.
    """
    v = parse_version(version)
    if v is None:
        raise UnparsedRange(f"crate version {version!r}")
    if vrange is None:
        return True
    if not isinstance(vrange, str):
        raise UnparsedRange(repr(vrange))
    # Evaluate every alternative so a malformed one cannot be hidden by a match.
    results = [_matches_clause(v, c) for c in vrange.split("||")]
    return any(results)


# --------------------------------------------------------------------------
# Vendored crates
# --------------------------------------------------------------------------

@dataclass
class Crate:
    path: str
    name: str
    version: str
    repo: str | None  # "owner/repo" on GitHub
    repo_note: str = ""


_GH_RE = re.compile(r"github\.com[:/]+([^/\s]+)/([^/\s#?]+)", re.I)


def github_repo(url) -> str | None:
    if not isinstance(url, str):
        return None
    m = _GH_RE.search(url)
    if not m:
        return None
    return f"{m.group(1)}/{m.group(2).removesuffix('.git')}"


def _load_toml(path: Path) -> dict:
    try:
        return tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, tomllib.TOMLDecodeError) as e:
        raise SourceError(f"cannot read {path}: {e}")


def _workspace_package(manifest: Path, vendor: Path, cache: dict) -> dict:
    """[workspace.package] of the nearest ancestor workspace (including itself)."""
    for d in [manifest.parent, *manifest.parent.parents]:
        ws = d / "Cargo.toml"
        if ws not in cache:
            cache[ws] = _load_toml(ws).get("workspace") if ws.exists() else None
        if cache[ws] is not None:
            return cache[ws].get("package", {}) or {}
        if d == vendor:
            break
    return {}


def _inherit(value, key, manifest, vendor, cache):
    if isinstance(value, dict) and value.get("workspace") is True:
        return _workspace_package(manifest, vendor, cache).get(key)
    return value


def enumerate_crates(root: Path) -> list[Crate]:
    vendor = root / "vendor"
    if not vendor.is_dir():
        raise SourceError(f"{vendor} not found")
    cache: dict = {}
    crates = []
    for manifest in sorted(vendor.rglob("Cargo.toml")):
        if "target" in manifest.relative_to(vendor).parts:
            continue
        pkg = _load_toml(manifest).get("package")
        if not isinstance(pkg, dict) or "name" not in pkg:
            continue  # virtual workspace manifest
        version = _inherit(pkg.get("version"), "version", manifest, vendor, cache)
        if not isinstance(version, str):
            raise SourceError(f"{manifest}: cannot resolve package version")
        repo_field = _inherit(pkg.get("repository"), "repository", manifest, vendor, cache)
        note = ""
        repo = github_repo(repo_field)
        vcs = manifest.parent / ".cargo_vcs_info.json"
        if repo is None and repo_field:
            note = f"repository {repo_field!r} is not on GitHub"
        elif repo is None:
            note = "no repository field"
        crates.append(Crate(str(manifest.parent.relative_to(root)), pkg["name"], version, repo, note))
        if vcs.exists() and repo is None:
            crates[-1].repo_note += " (.cargo_vcs_info.json has no repository URL)"
    if not crates:
        raise SourceError("no vendored crates found")
    return crates


def load_lock(root: Path) -> list[Crate]:
    path = root / "Cargo.lock"
    packages = _load_toml(path).get("package", [])
    if not isinstance(packages, list) or not packages:
        raise SourceError(f"{path}: no locked packages found")
    unique = {}
    for pkg in packages:
        if not isinstance(pkg, dict):
            raise SourceError(f"{path}: malformed package entry")
        name, version = pkg.get("name"), pkg.get("version")
        if not isinstance(name, str) or not name or not isinstance(version, str) or not version:
            raise SourceError(f"{path}: package entry without a name or version")
        unique.setdefault((name, version), Crate("Cargo.lock", name, version, None))
    return [unique[k] for k in sorted(unique)]


# --------------------------------------------------------------------------
# Sources
# --------------------------------------------------------------------------

def _norm(name: str) -> str:
    return name.strip().lower().replace("_", "-")


def github_headers() -> dict:
    h = {"Accept": "application/vnd.github+json", "X-GitHub-Api-Version": "2022-11-28"}
    token = os.environ.get("GITHUB_TOKEN")
    if token:
        h["Authorization"] = f"Bearer {token}"
    return h


UNAUTH_FALLBACK: set = set()


def fetch_repo_advisories(repo: str) -> list[dict]:
    try:
        return _fetch_repo_advisories(repo, github_headers())
    except HttpError as e:
        # Published advisories on public repositories are readable without
        # authentication. If the token is refused, retry without it; a failure
        # there still fails the check.
        if e.status in (401, 403, 404) and os.environ.get("GITHUB_TOKEN"):
            result = _fetch_repo_advisories(repo, {"Accept": "application/vnd.github+json"})
            UNAUTH_FALLBACK.add(repo)
            return result
        raise


def _fetch_repo_advisories(repo: str, headers: dict) -> list[dict]:
    out, url = [], f"{GITHUB_API}/repos/{repo}/security-advisories?per_page=100&state=published"
    while url:
        _, data, resp_headers = http(url, headers=headers)
        if not isinstance(data, list):
            raise SourceError(f"{repo}: unexpected advisories response")
        out.extend(data)
        url = None
        for part in (resp_headers.get("Link") or "").split(","):
            m = re.match(r'\s*<([^>]+)>;\s*rel="next"', part)
            if m:
                url = m.group(1)
    return [a for a in out if a.get("state", "published") == "published" and not a.get("withdrawn_at")]


@dataclass
class Finding:
    crate: Crate
    source: str
    advisory: str
    summary: str
    patched: str
    aliases: set = field(default_factory=set)
    ignored_by: dict | None = None
    cargo_audit_id: str | None = None
    informational: str | None = None

    def open(self):
        return not (self.ignored_by or self.cargo_audit_id or self.informational)

    def ids(self):
        return {self.advisory, *self.aliases}


def match_repo_advisories(crates: list[Crate], advisories: dict[str, list[dict]],
                          unparsed: list[str]) -> list[Finding]:
    findings = []
    for c in crates:
        if not c.repo:
            continue
        for adv in advisories.get(c.repo.lower(), []):
            for vuln in adv.get("vulnerabilities") or []:
                pkg = vuln.get("package") or {}
                eco = (pkg.get("ecosystem") or "").lower()
                if eco and eco not in RUST_ECOSYSTEMS:
                    continue
                if _norm(pkg.get("name") or "") != _norm(c.name):
                    continue
                vrange = vuln.get("vulnerable_version_range")
                try:
                    hit = range_matches(c.version, vrange)
                except UnparsedRange:
                    unparsed.append(f"{c.name} {c.version} ({c.path}): {adv.get('ghsa_id')} range {vrange!r} "
                                    f"is not a version range; not evaluated")
                    continue
                if hit:
                    findings.append(Finding(c, f"repo advisory ({c.repo})", adv.get("ghsa_id", "?"),
                                            adv.get("summary") or "", vuln.get("patched_versions") or "none listed",
                                            {i["value"] for i in adv.get("identifiers") or [] if isinstance(i, dict) and i.get("value")}))
    return findings


def osv_query(pairs: list[tuple[str, str]]) -> dict[tuple[str, str], list[str]]:
    """One querybatch for all unique (name, version) pairs; returns hit ids."""
    hits: dict[tuple[str, str], list[str]] = {}
    pending = list(pairs)
    while pending:
        chunk, pending = pending[:1000], pending[1000:]
        body = json.dumps({"queries": [
            {"package": {"name": n, "ecosystem": "crates.io"}, "version": v} for n, v in chunk]}).encode()
        _, data, _ = http(f"{OSV_API}/v1/querybatch", data=body, headers={"Content-Type": "application/json"})
        results = (data or {}).get("results")
        if not isinstance(results, list) or len(results) != len(chunk):
            raise SourceError("OSV querybatch: unexpected response")
        for pair, res in zip(chunk, results):
            ids = [v["id"] for v in res.get("vulns") or []]
            token = res.get("next_page_token")
            while token:
                q = {"package": {"name": pair[0], "ecosystem": "crates.io"}, "version": pair[1], "page_token": token}
                _, page, _ = http(f"{OSV_API}/v1/query", data=json.dumps(q).encode(),
                                  headers={"Content-Type": "application/json"})
                ids += [v["id"] for v in page.get("vulns") or []]
                token = page.get("next_page_token")
            if ids:
                hits[pair] = ids
    return hits


def osv_details(ids: set[str]) -> dict[str, dict]:
    def get(i):
        _, d, _ = http(f"{OSV_API}/v1/vulns/{urllib.parse.quote(i)}")
        return i, d
    with ThreadPoolExecutor(max_workers=CRATES_WORKERS) as pool:
        return dict(pool.map(get, sorted(ids)))


def osv_validate(detail: dict, c: Crate) -> None:
    """Validate the OSV ranges and events for this crate; raise UnparsedRange."""
    if not isinstance(detail, dict):
        raise UnparsedRange("OSV details are not an object")
    affected = detail.get("affected")
    if not isinstance(affected, list):
        raise UnparsedRange("OSV affected is missing or not a list")
    found = False
    for aff in affected:
        if not isinstance(aff, dict):
            raise UnparsedRange("malformed OSV affected entry")
        pkg = aff.get("package") or {}
        if not isinstance(pkg, dict):
            raise UnparsedRange("malformed OSV affected package")
        if _norm(pkg.get("name") or "") != _norm(c.name):
            continue
        eco = pkg.get("ecosystem")
        if eco and eco != "crates.io":
            continue
        found = True
        ranges = aff.get("ranges", [])
        versions = aff.get("versions", [])
        if not isinstance(ranges, list) or not isinstance(versions, list):
            raise UnparsedRange("OSV ranges or versions is not a list")
        if not ranges and not versions:
            raise UnparsedRange("OSV affected entry has no ranges or versions")
        for v in versions:
            if not isinstance(v, str) or parse_version(v) is None:
                raise UnparsedRange(f"OSV version {v!r}")
        for r in ranges:
            if not isinstance(r, dict):
                raise UnparsedRange(f"OSV range {r!r}")
            kind = r.get("type")
            events = r.get("events")
            if kind not in ("SEMVER", "ECOSYSTEM", "GIT"):
                raise UnparsedRange(f"OSV range type {kind!r}")
            if not isinstance(events, list) or not events:
                raise UnparsedRange(f"OSV range {r!r} has no events")
            for e in events:
                if not isinstance(e, dict) or len(e) != 1:
                    raise UnparsedRange(f"OSV event {e!r}")
                key, value = next(iter(e.items()))
                if key not in ("introduced", "fixed", "last_affected", "limit"):
                    raise UnparsedRange(f"OSV event {e!r}")
                if not isinstance(value, str) or not value:
                    raise UnparsedRange(f"OSV event {e!r}")
                if kind == "GIT":
                    continue
                if key == "limit" and value == "*":
                    continue
                if parse_version(value) is None:
                    raise UnparsedRange(f"OSV event {e!r}")
    if not found:
        raise UnparsedRange(f"OSV details contain no affected entry for {c.name}")


def osv_fixed(detail: dict, name: str) -> str:
    fixed = []
    for aff in detail.get("affected") or []:
        pkg = aff.get("package") or {}
        if _norm(pkg.get("name") or "") != _norm(name):
            continue
        for r in aff.get("ranges") or []:
            fixed += [e["fixed"] for e in r.get("events") or [] if "fixed" in e]
    return ", ".join(dict.fromkeys(fixed)) or "none listed"


def crates_io_status(pairs: list[tuple[str, str]]) -> dict[tuple[str, str], str]:
    """'yanked', 'ok' or 'not-published' per unique (name, version)."""
    def check(pair):
        n, v = pair
        status, data, _ = http(f"{CRATES_API}/crates/{urllib.parse.quote(n)}/{urllib.parse.quote(v)}", allow_404=True)
        if status == 404:
            return pair, "not-published"
        ver = (data or {}).get("version")
        if not isinstance(ver, dict) or "yanked" not in ver:
            raise SourceError(f"crates.io {n} {v}: unexpected response")
        return pair, "yanked" if ver["yanked"] else "ok"
    with ThreadPoolExecutor(max_workers=CRATES_WORKERS) as pool:
        return dict(pool.map(check, pairs))


# --------------------------------------------------------------------------
# Ignore list
# --------------------------------------------------------------------------

def load_ignores(path: Path) -> list[dict]:
    if not path.exists():
        raise SourceError(f"ignore list {path} not found")
    data = _load_toml(path)
    unknown = set(data) - {"ignore"}
    if unknown:
        raise SourceError(f"{path}: unknown top-level keys {sorted(unknown)}")
    entries = data.get("ignore", [])
    if not isinstance(entries, list):
        raise SourceError(f"{path}: 'ignore' must be an array of tables")
    for i, e in enumerate(entries, 1):
        if not isinstance(e, dict):
            raise SourceError(f"{path}: ignore entry {i} is not a table")
        extra = set(e) - {"id", "reason", "crate", "version"}
        if extra:
            raise SourceError(f"{path}: ignore entry {i} has unknown keys {sorted(extra)}")
        for key in ("id", "crate", "version", "reason"):
            if not isinstance(e.get(key), str) or not e[key].strip():
                raise SourceError(f"{path}: ignore entry {i} needs a non-empty '{key}'")
        if parse_version(e["version"]) is None or e["version"] != e["version"].strip():
            raise SourceError(f"{path}: ignore entry {i} ({e['id']}) needs an exact 'version'")
        e["used"] = False
    return entries


def apply_ignores(findings: list[Finding], ignores: list[dict]) -> None:
    for f in findings:
        for e in ignores:
            if e["id"] in f.ids() and e["crate"] == f.crate.name and e["version"] == f.crate.version:
                e["used"] = True
                if f.ignored_by is None:
                    f.ignored_by = e


AUDIT_WORKFLOW = ".github/workflows/cargo-audit.yml"
AUDIT_CONFIG = ".cargo/audit.toml"
AUDIT_ID = re.compile(r"(?:RUSTSEC-\d{4}-\d{4,}|GHSA(?:-[23456789cfghjmpqrvwx]{4}){3}|CVE-\d{4}-\d{4,})", re.I)


def load_cargo_audit(root: Path) -> tuple[set[str], set[str]]:
    """Read cargo-audit's accepted advisory IDs and its denied warning kinds."""
    accepted: set[str] = set()
    denied: set[str] = set()
    wf = root / AUDIT_WORKFLOW
    try:
        lines = wf.read_text(encoding="utf-8").splitlines()
    except (OSError, UnicodeError) as e:
        raise SourceError(f"cannot read {wf}: {e}")

    commands = []
    i = 0
    while i < len(lines):
        line = lines[i].strip()
        number = i + 1
        i += 1
        if not line or line.startswith("#"):
            continue
        if re.fullmatch(r"(?:-\s+)?name:\s*cargo audit", line):
            continue
        m = re.search(r"(?:^|\s)cargo\s+audit(?=\s|$)", line)
        if not m:
            if re.search(r"(?:^|\s)--ignore(?:\s|=|$)", line):
                raise SourceError(f"{wf}:{number}: --ignore outside a cargo audit command")
            continue
        command = line[m.start():].strip()
        while command.endswith("\\"):
            command = command[:-1]
            if i >= len(lines):
                raise SourceError(f"{wf}:{number}: unterminated cargo audit command")
            nxt = lines[i].strip()
            i += 1
            if not nxt or nxt.startswith("#"):
                raise SourceError(f"{wf}:{i}: unexpected line in cargo audit command")
            command += " " + nxt
        try:
            args = shlex.split(command, comments=True)
        except ValueError as e:
            raise SourceError(f"{wf}:{number}: cannot parse cargo audit command: {e}")
        commands.append(args)
    if not commands:
        raise SourceError(f"{wf}: no cargo audit command found")

    for args in commands:
        j = 2
        while j < len(args):
            arg = args[j]
            j += 1
            option, eq, value = arg.partition("=")
            if option not in ("--ignore", "--deny", "-D"):
                if arg.startswith("-D") and len(arg) > 2:
                    denied.add(arg[2:])
                elif arg in ("&&", "||", ";", "|"):
                    raise SourceError(f"{wf}: unsupported shell operator in cargo audit command: {arg}")
                continue
            if not eq:
                if j >= len(args):
                    raise SourceError(f"{wf}: {option} has no value")
                value = args[j]
                j += 1
            if option == "--ignore":
                if not AUDIT_ID.fullmatch(value):
                    raise SourceError(f"{wf}: invalid --ignore advisory ID {value!r}")
                accepted.add(value)
            else:
                denied.add(value)

    cfg = _load_toml(root / AUDIT_CONFIG)
    advisories = cfg.get("advisories")
    if not isinstance(advisories, dict):
        raise SourceError(f"{root / AUDIT_CONFIG}: missing or invalid [advisories] table")
    unknown = set(advisories) - {"ignore"}
    if unknown:
        raise SourceError(f"{root / AUDIT_CONFIG}: unsupported [advisories] keys {sorted(unknown)}")
    entries = advisories.get("ignore", [])
    if not isinstance(entries, list):
        raise SourceError(f"{root / AUDIT_CONFIG}: [advisories] ignore must be a list")
    for value in entries:
        if not isinstance(value, str) or not AUDIT_ID.fullmatch(value):
            raise SourceError(f"{root / AUDIT_CONFIG}: invalid ignored advisory ID {value!r}")
        accepted.add(value)
    invalid = denied - {"warnings", "unmaintained", "unsound", "yanked"}
    if invalid:
        raise SourceError(f"{wf}: unsupported cargo audit --deny values {sorted(invalid)}")
    return accepted, denied


def osv_informational(detail: dict, c: Crate, advisory: str) -> str | None:
    """Informational category of a RUSTSEC record; GHSA advisories are never informational."""
    if not advisory.startswith("RUSTSEC-"):
        return None
    candidates = [detail.get("database_specific")]
    for aff in detail.get("affected") or []:
        pkg = aff.get("package") or {}
        if _norm(pkg.get("name") or "") == _norm(c.name):
            candidates.append(aff.get("database_specific"))
    for db in candidates:
        if db is None:
            continue
        if not isinstance(db, dict):
            raise SourceError(f"OSV {advisory}: malformed database_specific")
        value = db.get("informational")
        if value is None:
            continue
        if value not in ("unmaintained", "unsound", "notice"):
            raise SourceError(f"OSV {advisory}: unknown informational category {value!r}")
        return value
    return None


def apply_cargo_audit(findings: list[Finding], accepted: set[str], denied: set[str]) -> None:
    # Repository advisories may not list the RUSTSEC aliases recorded by OSV.
    osv_aliases = {}
    for f in findings:
        if f.source == "OSV":
            key = (f.crate.name, f.crate.version)
            osv_aliases.setdefault(key, []).append(f.ids())
    for f in findings:
        ids = f.ids()
        changed = True
        while changed:
            changed = False
            for group in osv_aliases.get((f.crate.name, f.crate.version), []):
                if ids & group and not group <= ids:
                    ids |= group
                    changed = True
        if f.ignored_by is None:
            matches = sorted(ids & accepted)
            if matches:
                f.cargo_audit_id = matches[0]
                f.informational = None
        else:
            f.informational = None
        if f.informational and ("warnings" in denied or f.informational in denied):
            f.informational = None


# --------------------------------------------------------------------------
# Report
# --------------------------------------------------------------------------

def _row(f: Finding) -> str:
    c = f.crate
    return (f"| {c.name} | {c.version} | {c.path} | {f.source} | {f.advisory} | "
            f"{' '.join(f.summary.splitlines()).replace('|', '/')} | {f.patched} |")


HEADER = ("| Crate | Version | Path | Source | Advisory | Summary | Patched |\n"
          "|---|---|---|---|---|---|---|")


def build_report(crates, findings, ignores, unchecked, unparsed, not_published, errors, yanked=(),
                 locked_count=0, unused_count=0) -> str:
    active = [f for f in findings if f.open()]
    ignored = [f for f in findings if f.ignored_by]
    accepted = [f for f in findings if not f.ignored_by and f.cargo_audit_id]
    informational = [f for f in findings if not f.ignored_by and not f.cargo_audit_id and f.informational]
    repos = {c.repo.lower() for c in crates if c.repo}
    lines = ["# Crate advisory check", "",
             f"Checked {locked_count} unique Cargo.lock packages and {len(crates)} vendored crates present in Cargo.lock "
             f"from {len(repos)} upstream GitHub repositories. Skipped {unused_count} vendored crates not in Cargo.lock.", ""]
    if errors:
        lines += ["## Errors (check failed)", ""] + [f"- {e}" for e in errors] + [""]
    if active:
        lines += [f"## Findings: {len(active)}", "", HEADER] + [_row(f) for f in active] + [""]
    elif not errors:
        lines += ["No unignored findings.", ""]
    if accepted:
        lines += [f"## Accepted by cargo-audit: {len(accepted)}", "",
                  "<details>", f"<summary>Show {len(accepted)} findings accepted in {AUDIT_WORKFLOW} or {AUDIT_CONFIG}</summary>", "",
                  "| Crate | Version | Advisory | Accepted cargo-audit ID |", "|---|---|---|---|"] + [
                  f"| {f.crate.name} | {f.crate.version} | {f.advisory} | {f.cargo_audit_id} |" for f in accepted] + [
                  "", "</details>", ""]
    if informational:
        lines += [f"## Warnings: informational RustSec advisories: {len(informational)}", "",
                  "<details>", f"<summary>Show {len(informational)} informational advisories</summary>", "",
                  "| Crate | Version | Advisory | Category | Summary |", "|---|---|---|---|---|"] + [
                  f"| {f.crate.name} | {f.crate.version} | {f.advisory} | {f.informational} | "
                  f"{' '.join(f.summary.splitlines()).replace('|', '/')} |" for f in informational] + [
                  "", "</details>", ""]
    if yanked:
        lines += [f"## Warnings: yanked versions on crates.io: {len(yanked)}", "",
                  "| Crate | Version | Path |", "|---|---|---|"] + [
            f"| {c.name} | {c.version} | {c.path} |" for c in yanked] + [""]
    if ignored:
        hdr = HEADER.replace("| Patched |", "| Patched | Ignore reason |")
        lines += [f"## Ignored findings: {len(ignored)}", "", hdr, hdr.splitlines()[1] + "---|"] + [
            _row(f) + f" {f.ignored_by['reason'].replace('|', '/')} |" for f in ignored] + [""]
    stale = [e for e in ignores if not e["used"]]
    if stale:
        lines += ["## Warnings: stale ignore entries", ""] + [
            f"- {e['id']} ({e['crate']} {e['version']}) matched nothing" for e in stale] + [""]
    if UNAUTH_FALLBACK:
        lines += ["## Notes", "", "- GitHub token refused for repository advisories of "
                  + ", ".join(sorted(UNAUTH_FALLBACK)) + "; read without authentication.", ""]
    if unchecked:
        lines += [f"## Not checked against repository advisories: {len(unchecked)}", ""] + [
            f"- {c.name} {c.version} ({c.path}): {c.repo_note}" for c in unchecked] + [""]
    if not_published:
        lines += [f"## Not published on crates.io (yank status not applicable): {len(not_published)}", ""] + [
            f"- {n} {v}" for n, v in not_published] + [""]
    return "\n".join(lines)


# --------------------------------------------------------------------------
# Main
# --------------------------------------------------------------------------

def run(root: Path, ignore_path: Path) -> int:
    errors: list[str] = []
    locked = load_lock(root)
    locked_pairs = {(c.name, c.version) for c in locked}
    all_vendored = enumerate_crates(root)
    crates = [c for c in all_vendored if (c.name, c.version) in locked_pairs]
    ignores = load_ignores(ignore_path)
    accepted, denied = load_cargo_audit(root)
    findings: list[Finding] = []
    unparsed: list[str] = []

    unique_repos = {}
    for c in crates:
        if c.repo:
            unique_repos.setdefault(c.repo.lower(), c.repo)
    repos = [unique_repos[k] for k in sorted(unique_repos)]
    advisories: dict[str, list[dict]] = {}
    with ThreadPoolExecutor(max_workers=8) as pool:
        futures = {r: pool.submit(fetch_repo_advisories, r) for r in repos}
        for r, fut in futures.items():
            try:
                advisories[r.lower()] = fut.result()
            except SourceError as e:
                errors.append(f"repository advisories for {r}: {e}")
    findings += match_repo_advisories(crates, advisories, unparsed)
    vendored_pairs = {(c.name, c.version) for c in crates}
    # Reuse the fetched repository advisories for locked packages from the same
    # upstream projects; some of these advisories are absent from OSV.
    advisory_names = {
        repo: {_norm((v.get("package") or {}).get("name") or "")
               for a in advs for v in a.get("vulnerabilities") or []}
        for repo, advs in advisories.items()
    }
    others = [c for c in locked if (c.name, c.version) not in vendored_pairs]
    for repo in repos:
        names = advisory_names.get(repo.lower(), set())
        related = [Crate(c.path, c.name, c.version, repo) for c in others if _norm(c.name) in names]
        findings += match_repo_advisories(related, advisories, unparsed)

    pairs = sorted({(c.name, c.version) for c in crates})
    try:
        hits = osv_query(sorted(locked_pairs))
        details = osv_details({i for ids in hits.values() for i in ids})
        by_pair: dict[tuple[str, str], list[Crate]] = {}
        for c in crates + others:
            by_pair.setdefault((c.name, c.version), []).append(c)
        for pair, ids in hits.items():
            for i in ids:
                d = details[i]
                if isinstance(d, dict) and d.get("withdrawn"):
                    continue
                for c in by_pair[pair]:
                    try:
                        osv_validate(d, c)
                    except UnparsedRange as e:
                        unparsed.append(f"{c.name} {c.version} ({c.path}): OSV {i}: {e}")
                        continue
                    findings.append(Finding(c, "OSV", i, d.get("summary") or "", osv_fixed(d, c.name),
                                            set(d.get("aliases") or []),
                                            informational=osv_informational(d, c, i)))
    except SourceError as e:
        errors.append(f"OSV: {e}")

    not_published = []
    yanked = []
    try:
        status = crates_io_status(pairs)
        not_published = [p for p in pairs if status[p] == "not-published"]
        for c in crates:
            if status[(c.name, c.version)] == "yanked":
                yanked.append(c)
    except SourceError as e:
        errors.append(f"crates.io: {e}")

    errors += [f"unparseable advisory range: {u}" for u in dict.fromkeys(unparsed)]
    apply_ignores(findings, ignores)
    apply_cargo_audit(findings, accepted, denied)
    unchecked = [c for c in crates if not c.repo]
    report = build_report(crates, findings, ignores, unchecked, unparsed, not_published, errors, yanked,
                          len(locked), len(all_vendored) - len(crates))
    print(report)
    summary = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary:
        with open(summary, "a", encoding="utf-8") as fh:
            fh.write(report + "\n")
    for e in ignores:
        if not e["used"]:
            print(f"::warning::stale ignore entry {e['id']} matched nothing")
    if errors:
        return 2
    return 1 if any(f.open() for f in findings) else 0


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--root", default=".", help="repository root (default: current directory)")
    ap.add_argument("--ignore", default=None, help=f"ignore list (default: <root>/{DEFAULT_IGNORE})")
    args = ap.parse_args(argv)
    root = Path(args.root).resolve()
    ignore = Path(args.ignore) if args.ignore else root / DEFAULT_IGNORE
    try:
        return run(root, ignore)
    except SourceError as e:
        print(f"error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
