#!/usr/bin/env python3
"""Check that an image uses no file whose changes would not rebuild it.

usage: check-image-inputs.py WORKFLOW

WORKFLOW is docker.yml or docker-localnet.yml. classify-node-changes.sh --image
decides which changed paths do not count for its image. This script collects the
repository paths the image is made from and tested with, and fails when that
classifier ignores one of them. It looks at:

- the workflow, and the actions, scripts and Dockerfile it names, directly or
  through each other;
- paths in Rust code and in manifests that lead out of their own directory;
- symbolic links.

It reads names, so it cannot see a path that is put together at run time.
"""

import fnmatch
import os
import posixpath
import re
import subprocess
import sys
import tomllib
from collections.abc import Iterable, Iterator

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "../..")
CLASSIFIER = ".github/scripts/classify-node-changes.sh"
# These decide whether to build; the paths they name do not go into the image.
DECISION = {CLASSIFIER, ".github/scripts/find-published-image.sh"}
TOOL_DIRECTORIES = (".github/actions/", ".github/scripts/", "scripts/")
TEST_CODE = re.compile(r"(^|/)(tests/|tests\.rs$)")

Use = tuple[str, str]  # (file, path that this file uses)


def run(*command: str, stdin: str | None = None) -> str:
    return subprocess.run(command, input=stdin, stdout=subprocess.PIPE, text=True, check=True).stdout


def read(path: str) -> str:
    with open(path, encoding="utf-8", errors="ignore") as file:
        return file.read()


def ignored(workflow: str, paths: Iterable[str]) -> set[str]:
    lines = "".join(f"{path}\n" for path in paths)
    return set(run(CLASSIFIER, "--image", workflow, "--ignored", stdin=lines).splitlines())


class Repository:
    def __init__(self) -> None:
        entries = [line.split("\t") for line in run("git", "-c", "core.quotePath=false", "ls-files", "-s").splitlines()]
        self.files = {path for _, path in entries}
        self.links = {path for mode, path in entries if mode.startswith("120000")}
        self.directories = {"."}
        for path in self.files:
            while (path := posixpath.dirname(path)) and path not in self.directories:
                self.directories.add(path)

    def as_file(self, path: str) -> str:
        """A directory counts like a new file in it."""
        return posixpath.join(path, "new") if path in self.directories else path

    def crate(self, path: str) -> str:
        directory = posixpath.dirname(path)
        while directory and posixpath.join(directory, "Cargo.toml") not in self.files:
            directory = posixpath.dirname(directory)
        return directory

    def copied(self, dockerfile: str) -> Iterator[str]:
        """What COPY and ADD take from the repository in the stages CI builds."""
        text = re.sub(r"\\\n", " ", dockerfile)
        text = re.sub(r"(?s)\nFROM \S+ AS source-builder\n.*?(?=\nFROM )", "", text)
        for arguments in re.findall(r"(?m)^(?:COPY|ADD) (.*)", text):
            if "--from=" in arguments:
                continue
            words = [word for word in arguments.split() if not word.startswith("--")]
            for source in map(posixpath.normpath, words[:-1]):
                inside = "" if source == "." else source + "/"
                yield source
                for path in self.files:
                    if path.startswith(inside) or (
                        path.count("/") == source.count("/") and fnmatch.fnmatch(path, source)
                    ):
                        yield path

    def build_files(self, workflow: str) -> Iterator[Use]:
        """The workflow, and whatever it and the files it names mention."""
        tools: dict[str, str] = {}
        for path in self.files:
            if path.startswith(TOOL_DIRECTORIES) and not path.endswith((".md", "/action.yml")):
                tools[posixpath.basename(path)] = path
        todo = [f".github/workflows/{workflow}"]
        for name in todo:
            text = re.sub(r"(?m)^\s*#.*|https?://\S+", "", read(name))
            if posixpath.basename(name).startswith("Dockerfile"):
                yield from ((name, path) for path in self.copied(text))
            for word in set(re.findall(r"[\w./${}-]*\w", text)):
                path = posixpath.normpath(re.sub(r"^(.*\}|\$\w+)/", "", word))
                if posixpath.join(path, "action.yml") in self.files:
                    path = posixpath.join(path, "action.yml")
                if path not in self.files:
                    base = posixpath.basename(path)
                    # Without the suffix for a Python import.
                    path = tools.get(base) or tools.get(f"{base}.py") or path
                # Scripts look other workflows up by name; only `uses` runs one.
                if path.startswith(".github/workflows/") and f"uses: ./{path}" not in text:
                    continue
                if path in self.files or (path in self.directories and "/" in path):
                    yield name, self.as_file(path)
                is_tool = path.startswith(TOOL_DIRECTORIES) or posixpath.basename(path).startswith("Dockerfile")
                if path in self.files and is_tool and path not in todo and path not in DECISION:
                    todo.append(path)

    def rust_paths(self) -> Iterator[Use]:
        """Strings in Rust code that lead out of their directory or to a document."""
        for name in self.files:
            if not name.endswith(".rs") or TEST_CODE.search(name):
                continue
            crate = self.crate(name)
            code = re.sub(r"(?m)^\s*//.*", "", read(name))
            for literal in re.findall(r'"([^"\s]*(?:/|\.mdx?)[^"\s]*)"', code):
                # The root crate reaches everything without "..".
                if crate and "../" not in literal and not literal.endswith((".md", ".mdx")):
                    continue
                for base in {posixpath.dirname(name), crate}:
                    path = posixpath.normpath(posixpath.join(base, literal.lstrip("/")))
                    if not path.startswith(".."):
                        yield name, self.as_file(path)

    def manifest_paths(self) -> Iterator[Use]:
        def walk(node: object, key: str = "") -> Iterator[str]:
            if isinstance(node, dict):
                for child, value in node.items():
                    if child not in ("dev-dependencies", "test", "bench", "example"):
                        yield from walk(value, child)
            elif isinstance(node, list):
                for value in node:
                    yield from walk(value)
            elif key == "path" and isinstance(node, str):
                yield node

        for name in self.files:
            if posixpath.basename(name) == "Cargo.toml" and not TEST_CODE.search(name):
                for path in walk(tomllib.loads(read(name))):
                    yield name, self.as_file(posixpath.normpath(posixpath.join(posixpath.dirname(name), path)))

    def link_targets(self) -> Iterator[Use]:
        for link in self.links:
            target = posixpath.normpath(posixpath.join(posixpath.dirname(link), os.readlink(link)))
            yield link, self.as_file(target)


def main() -> int:
    if len(sys.argv) != 2:
        print("usage: check-image-inputs.py WORKFLOW", file=sys.stderr)
        return 2
    workflow = sys.argv[1]
    os.chdir(ROOT)
    repository = Repository()
    uses = set(repository.build_files(workflow))
    uses |= set(repository.rust_paths()) | set(repository.manifest_paths()) | set(repository.link_targets())

    def owner(name: str) -> str:
        """Every manifest counts, also that of a crate whose code does not."""
        return re.sub(r"/Cargo\.toml$", "/new", name)

    skipped = ignored(workflow, {path for use in uses for path in (owner(use[0]), use[1])})
    # An ignored file may use ignored files: neither is in the image.
    wrong = sorted(use for use in uses if use[1] in skipped and owner(use[0]) not in skipped)
    for name, path in wrong:
        print(f"{name} uses {path}, but a change of it would not rebuild the image of {workflow}", file=sys.stderr)
    if wrong:
        print(f"Fix: let {CLASSIFIER} count these paths, or do not use them.", file=sys.stderr)
        return 1
    print(f"image inputs of {workflow}: {len(uses)} uses checked")
    return 0


if __name__ == "__main__":
    sys.exit(main())
