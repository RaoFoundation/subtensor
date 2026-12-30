#!/usr/bin/env python3
"""Fail closed if disallowed workspace dependency features or crates appear."""

import re
import subprocess


HICKORY_FEATURES = {
    ("hickory-proto", (0, 24, 4)): {"mdns", "socket2", "tokio", "tokio-runtime"},
    ("hickory-resolver", (0, 24, 4)): {
        "ipconfig",
        "resolv-conf",
        "system-config",
        "tokio",
        "tokio-runtime",
    },
    ("hickory-proto", (0, 25, 2)): {"futures-io", "std", "tokio"},
    ("hickory-resolver", (0, 25, 2)): {"default", "system-config", "tokio"},
}


def package_features(line: str) -> re.Match[str] | None:
    match = re.match(r"^(\S+) v(\d+)\.(\d+)\.(\d+)\b(.*)$", line)
    if match is None:
        return None
    name, major, minor, patch, features = match.groups()
    return re.match(
        r"(\S+) (\d+) (\d+) (\d+) (?:\([^)]*\) )?(.*)",
        f"{name} {major} {minor} {patch} {features.lstrip()}",
    )


def violations(tree: str) -> list[str]:
    failures = set()
    for line in tree.splitlines():
        package = package_features(line)
        if package is None:
            continue
        name, major, minor, patch, features = package.groups()
        version = (int(major), int(minor), int(patch))
        if name == "ruzstd" and (
            version < (0, 9, 1) or (version == (0, 9, 1) and features.startswith("-"))
        ):
            failures.add("disallowed ruzstd version in the active build graph")
        if name == "wasmtime" and any(
            feature in {"async", "gc"} or feature.startswith("gc-")
            for feature in re.split(r"[,\s]+", features)
        ):
            failures.add("wasmtime async or gc feature is enabled")
        if name == "wasmtime" and "component-model" in re.split(r"[,\s]+", features):
            failures.add("wasmtime component-model feature is enabled")
        if name == "wasmtime" and any(
            feature.startswith(("wasi", "component-model", "runtime"))
            for feature in re.split(r"[,\s]+", features)
        ):
            failures.add("wasmtime wasi, component-model, or host-runtime feature is enabled")
        if name in {"wasmtime-wasi", "wasmtime-wasi-http", "wasi-common"}:
            failures.add("wasi crate entered the build graph")
        if name in {"libp2p-quic", "quinn", "quinn-proto", "quinn-udp"}:
            failures.add("quic crate entered the build graph")
        if name == "libp2p":
            active_features = set(re.split(r"[,\s]+", features.split(" (*")[0]))
            if not {"dns", "noise"} <= active_features or "quic" in active_features:
                failures.add("libp2p dns/noise/quic feature set changed")
        if name in {"hickory-proto", "hickory-resolver"}:
            active_features = set(
                filter(None, re.split(r"[,\s]+", features.split(" (*")[0]))
            )
            allowed_features = HICKORY_FEATURES.get((name, version))
            if (
                allowed_features is None
                or active_features != allowed_features
                or any(feature.startswith("dnssec") for feature in active_features)
            ):
                failures.add("hickory version or feature set changed")
    return sorted(failures)


def main() -> None:
    proc = subprocess.run(
        [
            "cargo",
            "tree",
            "--locked",
            "--workspace",
            "--all-features",
            "--target",
            "all",
            "--prefix",
            "none",
            "--format",
            "{p} {f}",
        ],
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise SystemExit(proc.stderr.strip() or f"cargo tree failed with exit {proc.returncode}")
    tree = proc.stdout
    if not tree.strip():
        raise SystemExit("Cargo returned an empty dependency graph")
    failures = violations(tree)
    if failures:
        raise SystemExit("\n".join(failures))
    print("workspace feature exclusions verified")


if __name__ == "__main__":
    main()
