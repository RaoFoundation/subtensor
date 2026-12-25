#!/usr/bin/env python3
"""Measure what calls really cost, and compare that with a base commit or with weights.rs.

    weights.py compare --node NODE --base WASM --runtime WASM --out DIR (--base-source DIR | --private)
    weights.py exact   --node NODE --runtime WASM --out DIR (--base-source DIR | --private)
    weights.py exact   --node NODE --runtime WASM --out DIR (--pallets NAMES | --calls NAMES)
    weights.py check   --node NODE --runtime WASM --out DIR [--previous FILE]

`compare` is for pull requests. It runs every benchmark on both runtimes, many at a
time, and measures again what looks different. Times on a busy machine are too long, but
equally so for both runtimes, so only their ratio is used. DIR/weights.json lists the
calls that changed noticeably, that are new, or that no longer run or exist. With
--base-source it leaves out calls that cost far more than their weight already in the base
commit, because the output is then public.

`exact` measures one benchmark at a time and gives numbers for weights.rs. It needs a
production build and a machine that does nothing else. Without a selection it measures
the changed and new calls in DIR/weights.json and completes that file.

`check` runs every benchmark once like `compare` and lists the calls that cost far more
than weights.rs says. Its output names them, so it must stay private.

A weight is time plus database reads and writes. It limits what fits into a block. The
billed fee is a different thing: runtime/src/staking_fee.rs lowers it for some calls.

Run it from the repository root. NODE and WASM need the feature `runtime-benchmarks`.
Exit status: 0 done; 1 an error, a benchmark that ran before no longer runs (`compare`,
`exact`) or there is something new to look at (`check`).
"""

from __future__ import annotations

import argparse
import ast
import itertools
import json
import os
import re
import subprocess
import sys
import tempfile
import threading
import time
from collections import defaultdict
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path

# A change is worth telling from here on, in percent of the whole weight and in picoseconds.
REPORT, REPORT_MIN = 10, 10_000_000
# A call is measured again from here on. Lower than REPORT, so that one lucky sample does not
# hide a change that is just big enough.
SUSPECT = 6
# How often a call is measured again. Some benchmarks are up to a third slower in some
# processes. By chance these can all be on one side, so if only the time still differs by
# REPORT after RECHECKS, there are up to MORE_RECHECKS.
RECHECKS, MORE_RECHECKS = 2, 4
# A call is underpriced when it costs this many times its weight and this much more.
UNDERPRICED, UNDERPRICED_MIN = 3, 10_000_000_000
# Quick costs can be this much too low. It decides which calls are kept out of public output.
QUICK_MARGIN = 1.5
# A call that was underpriced already is news again when it costs this many times more of its
# weight than in the last run. In six runs of the same code, costs differed by up to 1.14.
WORSE = 1.5
READ, WRITE = 25_000_000, 100_000_000  # RocksDbWeight, picoseconds

# Exact times are multiplied by this to get the reference machine's, an AMD EPYC 7763: the
# median ratio of 240 benchmarks run with the same steps and repeats on both on 2026-12-23.
# Nine in ten of them lie between 1.97 and 3.09. Measure it again for another CPU model.
TIME_FACTOR = 2.38
CPU_MODEL = "AMD Ryzen 9 9950X"
EXACT_INPUTS, EXACT_REPEATS = 10, 10
# The same for quick times. With a release build and 8 or 16 processes at a time, these are
# 1.39 to 1.50 times the exact ones (median of 389 benchmarks, ten runs on 2026-12-25).
QUICK_FACTOR = TIME_FACTOR / 1.45

# Has weights and benchmarks, but the runtime's `define_benchmarks!` does not list it.
NOT_REGISTERED = {"pallet_multisig"}
TEMPLATE = Path(".maintain/frame-weight-template.hbs")
FEES = Path("runtime/src/staking_fee.rs")
FEE_RATE = Path("pallets/transaction-fee/src/lib.rs")
Inputs = tuple[tuple[str, int], ...]


# --- Running benchmarks -------------------------------------------------------------------


@dataclass
class Samples:
    """What was measured for one benchmark: per input, all times and the last counts."""

    times: dict[Inputs, list[int]] = field(default_factory=lambda: defaultdict(list))
    counts: dict[Inputs, tuple[int, int]] = field(default_factory=dict)
    seconds: float = 0.0  # how long the last run of this benchmark took, with its set-up

    def quick(self, inputs: Inputs) -> dict[str, int]:
        """The cost with these inputs, from the fastest quick time."""
        return totals(min(self.times[inputs]) * 1000 * QUICK_FACTOR, self.counts[inputs])


@dataclass
class Runtime:
    wasm: Path
    names: list[str] = field(default_factory=list)  # "pallet::benchmark"
    others: list[str] = field(default_factory=list)  # of pallets that have no weights.rs here
    failed: set[str] = field(default_factory=set)
    samples: dict[str, Samples] = field(default_factory=lambda: defaultdict(Samples))


def physical_cores() -> list[str]:
    """The usable CPUs as lists for taskset, one per physical core."""
    cores = []
    for cpu in sorted(os.sched_getaffinity(0)):
        siblings = Path(f"/sys/devices/system/cpu/cpu{cpu}/topology/thread_siblings_list")
        name = siblings.read_text(encoding="utf-8").strip()
        if name not in cores:
            cores.append(name)
    return cores


class Bench:
    def __init__(self, node: Path, work: Path, pallets: dict[str, Path]) -> None:
        self.node, self.work, self.pallets = node.resolve(), work, pallets
        self.started = time.monotonic()
        (work / "wasm-cache").mkdir(parents=True, exist_ok=True)

    def say(self, text: str) -> None:
        print(f"{time.monotonic() - self.started:6.1f} s  {text}", flush=True)

    def command(self, wasm: Path, pallets: str, benchmarks: str, *options: object) -> list[str]:
        return [
            str(self.node), "benchmark", "pallet", f"--runtime={wasm}",
            "--genesis-builder=runtime", "--genesis-builder-preset=benchmark",
            f"--wasm-cache={self.work / 'wasm-cache'}",
            f"--pallet={pallets}", f"--extrinsic={benchmarks}", *map(str, options),
        ]  # fmt: skip

    def list(self, runtimes: list[Runtime]) -> None:
        """Compile the runtimes for all later processes, and read which benchmarks they have."""
        listings = [
            subprocess.Popen(
                self.command(runtime.wasm, "*", "*", "--list=all", "--no-csv-header"),
                stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True,
            )
            for runtime in runtimes
        ]  # fmt: skip
        for runtime, listing in zip(runtimes, listings):
            output, _ = listing.communicate()
            if listing.returncode != 0:
                raise RuntimeError("the node cannot list the benchmarks of the runtime")
            for line in output.splitlines():
                pallet, _, benchmark = (part.strip() for part in line.partition(","))
                if pallet and benchmark:
                    names = runtime.names if pallet in self.pallets else runtime.others
                    names.append(f"{pallet}::{benchmark}")
            if not runtime.names:
                raise RuntimeError("the node lists no benchmarks of the runtime")

    def run(self, runtime: Runtime, command: list[str], result: Path) -> None:
        """Run one process and take over its samples."""
        process = subprocess.Popen(
            [*command, f"--json-file={result}"],
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, errors="replace",
        )  # fmt: skip
        assert process.stderr is not None
        marks: list[tuple[str, float]] = []
        failed, tail = [], []
        for line in process.stderr:
            if match := re.search(r"Starting benchmark: (\w+::\w+)", line):
                marks.append((match[1], time.monotonic()))
            elif match := re.fullmatch(r"- (\w+::\w+)", line.strip()):
                failed.append(match[1])
            else:
                tail = [*tail[-19:], line]
        ended = time.monotonic()
        if process.wait() != 0 and not failed:
            raise RuntimeError(f"a benchmark process failed:\n{''.join(tail)}")
        runtime.failed.update(failed)
        for (name, start), (_, end) in zip(marks, [*marks[1:], ("", ended)]):
            runtime.samples[name].seconds = end - start
        for entry in json.loads(result.read_bytes()):
            name = "::".join(
                part if isinstance(part, str) else bytes(part).decode()
                for part in (entry["pallet"], entry["benchmark"])
            )
            if name in failed:
                continue
            samples = runtime.samples[name]
            inputs = lambda row: tuple((str(n), int(v)) for n, v in row["components"])
            for row in entry["time_results"]:
                samples.times[inputs(row)].append(row["extrinsic_time"])
            for row in entry["db_results"]:
                samples.counts[inputs(row)] = (row["reads"], row["writes"])

    def sweep(self, runtimes: list[Runtime], names: set[str], groups: int, workers: int, *options: str) -> None:
        """Run the benchmarks `names` on all runtimes at the same time, each process on its own
        cores. The `workers` processes of a runtime share the work, so none waits for a long
        list. Each group repeats all of it in processes of its own."""
        cores = physical_cores()
        processes = groups * workers * len(runtimes)
        errors: list[BaseException] = []

        def worker(index: int, runtime: Runtime, shared: Path) -> None:
            pinned = cores[index::processes] or cores
            try:
                self.run(
                    runtime,
                    [
                        "taskset", "--cpu-list", ",".join(pinned),
                        *self.command(runtime.wasm, ",".join(self.pallets), "*"),
                        "--steps=2", "--repeat=1", "--quiet", "--partial-results", f"--shared-work={shared}", *options,
                    ],
                    shared / f"result {index}.json",
                )  # fmt: skip
            except BaseException as error:  # noqa: BLE001 - raised below, in the main thread
                errors.append(error)

        with tempfile.TemporaryDirectory(dir=self.work) as directory:
            threads = []
            for group in range(groups):
                for side, runtime in enumerate(runtimes):
                    shared = Path(directory, f"{group} {side}")
                    shared.mkdir()
                    # A benchmark with a file counts as taken.
                    for name in runtime.names:
                        if name not in names:
                            (shared / name.replace("::", ".")).touch()
                    for _ in range(workers):
                        threads.append(threading.Thread(target=worker, args=(len(threads), runtime, shared)))
            for thread in threads:
                thread.start()
            for thread in threads:
                thread.join()
        if errors:
            raise errors[0]

    def sweep_all(self, runtimes: list[Runtime], processes: int) -> None:
        """Take many samples of fast benchmarks and one of slow ones. That takes about as long
        as the slowest benchmark."""
        self.sweep(
            runtimes, {name for runtime in runtimes for name in runtime.names}, 1, processes // len(runtimes),
            "--external-repeat=20", "--external-repeat-limit=60",
        )  # fmt: skip
        self.say("ran every benchmark")

    def sweep_again(self, runtimes: list[Runtime], names: set[str]) -> None:
        """Take more samples of a few benchmarks. Some are a third slower in some processes, for
        as long as these run. So use as many new ones as fit into a few seconds, but not more
        than eight, which disturb each other less."""
        seconds = sum(runtimes[-1].samples[name].seconds for name in names)
        groups = next(g for g in (4, 2, 1) if g == 1 or seconds * g <= 20)
        self.sweep(
            runtimes, names, groups, 8 // len(runtimes) // groups,
            "--no-verify", "--external-repeat=50", "--external-repeat-limit=200",
        )  # fmt: skip


# --- Reading weights and fees in the source -----------------------------------------------


class N(int):
    """A number or a weight in Rust code. Weights are picoseconds: the runtime turns
    reads and writes into time as well."""

    def saturating_add(self, other: int) -> N:
        return N(self + other)

    def saturating_sub(self, other: int) -> N:
        return N(max(0, self - other))

    def saturating_mul(self, other: int) -> N:
        return N(self * other)

    def max(self, other: int) -> N:
        return N(max(self, other))


@dataclass
class DbWeight:
    read: int = READ
    write: int = WRITE

    def reads_writes(self, reads: int, writes: int) -> N:
        return N(reads * self.read + writes * self.write)

    def reads(self, reads: int) -> N:
        return self.reads_writes(reads, 0)

    def writes(self, writes: int) -> N:
        return self.reads_writes(0, writes)


def totals(time: float, counts: tuple[int, int]) -> dict[str, int]:
    reads, writes = counts
    time = round(time)
    return {"time": time, "reads": reads, "writes": writes, "weight": time + reads * READ + writes * WRITE}


METHODS = {
    N: {"saturating_add", "saturating_sub", "saturating_mul", "max"},
    DbWeight: {"reads_writes", "reads", "writes"},
}
UNREADABLE = (SyntaxError, TypeError, ValueError, KeyError, RecursionError)


def closing(text: str, start: int) -> int:
    """Index of the bracket that closes the one just before `start`."""
    depth = 1
    while depth:
        depth += {"{": 1, "(": 1, "}": -1, ")": -1}.get(text[start], 0)
        start += 1
    return start - 1


class Weights:
    """The weight functions of a weights.rs as the runtime sees them: those of
    SubstrateWeight, else the default in the trait, and free helper functions."""

    def __init__(self, text: str) -> None:
        self.database = DbWeight()
        self.functions: dict[str, tuple[list[str], str]] = {}
        text = text.partition("impl WeightInfo for ()")[0]
        # SubstrateWeight comes last, so it replaces the defaults.
        for match in re.finditer(r"fn (\w+)\(([^)]*)\)\s*->\s*Weight\s*\{", text):
            parameters = re.findall(r"(\w+)\s*:", re.sub(r"\w+::", "", match[2]))
            body = text[match.end() : closing(text, match.end())]
            self.functions[match[1]] = ([p.lstrip("_") for p in parameters], re.sub(r"(?<!\w)_(?=[a-z]\b)", "", body))

    def call(self, name: str, args: list) -> N:
        parameters, code = self.functions[name]
        return self.evaluate(code, dict(zip(parameters, args, strict=True)))

    def at(self, name: str, inputs: dict[str, int]) -> dict[str, int]:
        def weight(read: int, write: int) -> int:
            self.database = DbWeight(read, write)
            return int(self.call(name, [N(inputs[p]) for p in self.functions[name][0]]))

        try:
            time = weight(0, 0)
            return totals(time, (weight(1, 0) - time, weight(0, 1) - time))
        finally:
            self.database = DbWeight()

    def evaluate(self, code: str, variables: dict) -> N:
        """The value of a Rust weight expression; an exception if it is more than
        arithmetic on weights."""
        for pattern, python in (
            (r"//[^\n]*", ""),
            (r"(?:T::DbWeight|RocksDbWeight|<T as [\w:]+>::DbWeight)::get\(\)", "DB"),
            (r"(?:(?:T|<T as [\w:]+>)::WeightInfo|Self|crate::weights)::", "W."),
            (r"(?<![\w.])flow_exit\(", "W.flow_exit("),
            (r"Weight::from_parts\(", "from_parts("),
            (r"Weight::zero\(\)", "0"),
            (r"(?:DispatchClass|Pays)::\w+", "0"),
            (r"\.into\(\)", ""),
            (r"\b(\d[\d_]*?)(?:_?u(?:32|64))?\b", lambda number: str(int(number[1].replace("_", "")))),
        ):
            code = re.sub(pattern, python, code)
        # What is left looks like Python. It is only parsed, never run.
        value = self.value(ast.parse(f"({code})", mode="eval").body, {"DB": self.database, **variables})
        if not isinstance(value, N):
            raise TypeError("not a weight")
        return value

    def value(self, node: ast.expr, variables: dict) -> N | DbWeight:
        """Knows numbers, `variables`, + - *, weight functions and the METHODS; the rest is an error."""
        match node:
            case ast.Constant(value=int(number)) if not isinstance(number, bool):
                return N(number)
            case ast.Name(id=name):
                return variables[name]
            case ast.Tuple(elts=[weight, *_]):  # with the dispatch class and whether it pays
                return self.value(weight, variables)
            case ast.BinOp(left=left, op=ast.Add() | ast.Sub() | ast.Mult() as operator, right=right):
                a, b = self.value(left, variables), self.value(right, variables)
                if isinstance(a, N) and isinstance(b, N):
                    return N(a + b if isinstance(operator, ast.Add) else a - b if isinstance(operator, ast.Sub) else a * b)
            case ast.Call(func=ast.Name(id="from_parts"), args=[weight, _], keywords=[]):
                return self.value(weight, variables)
            case ast.Call(func=ast.Attribute(value=ast.Name(id="W"), attr=name), args=args, keywords=[]):
                return self.call(name, [self.value(arg, variables) for arg in args])
            case ast.Call(func=ast.Attribute(value=on, attr=name), args=args, keywords=[]):
                receiver = self.value(on, variables)
                numbers = [self.value(arg, variables) for arg in args]
                if name in METHODS[type(receiver)] and all(isinstance(number, N) for number in numbers):
                    return getattr(receiver, name)(*numbers)
        raise TypeError("not arithmetic on weights")


@dataclass
class Fee:
    """What a call is charged, in picoseconds of weight; None where this script cannot read it."""

    weight: int | None  # everything the call's annotation declares
    cap: int | None  # no more than this is billed
    free: bool = False  # `Pays::No`: nothing is billed


class Source:
    """The weights and fees declared in the checked-out source."""

    def __init__(self, root: Path = Path()) -> None:
        self.pallets: dict[str, Path] = {}
        for manifest in sorted((root / "pallets").glob("*/Cargo.toml")):
            name = re.search(r'^name\s*=\s*"([^"]+)"', manifest.read_text(encoding="utf-8"), re.MULTILINE)
            if name and (manifest.parent / "src/weights.rs").is_file():
                self.pallets[name[1].replace("-", "_")] = manifest.parent
        self.weights = {p: Weights((d / "src/weights.rs").read_text(encoding="utf-8")) for p, d in self.pallets.items()}
        self.annotations = {p: annotations(d / "src") for p, d in self.pallets.items()}
        text = (root / FEES).read_text(encoding="utf-8")
        start = text.index("pub fn fee_weight_cap")
        self.caps: dict[str, int] = {}
        for names, value in re.findall(
            r"((?:\|?\s*SubtensorCall::\w+ \{ \.\. \}\s*)+)=>\s*\{?\s*([\d_]+)", text[start : text.index("\n}\n", start)]
        ):
            self.caps |= {name: int(value) for name in re.findall(r"SubtensorCall::(\w+)", names)}
        rate = re.search(r"WEIGHT_FEE_PER_REF_TIME: Perbill = Perbill::from_parts\(([\d_]+)\)", (root / FEE_RATE).read_text(encoding="utf-8"))
        if rate is None or not self.caps:
            raise RuntimeError(f"cannot read the fee rate in {FEE_RATE} or the fee caps in {FEES}")
        self.rao_per_picosecond = int(rate[1]) / 1e9

    def declared(self, name: str, inputs: dict[str, int]) -> dict[str, int] | None:
        """The weight that weights.rs gives a benchmark."""
        pallet, function = name.split("::")
        if pallet not in self.weights:
            return None
        try:
            return self.weights[pallet].at(function, inputs)
        except UNREADABLE:
            return None

    def has(self, name: str) -> bool:
        """Whether weights.rs has a function for the benchmark."""
        pallet, function = name.split("::")
        return pallet in self.weights and function in self.weights[pallet].functions

    def fee(self, name: str, inputs: dict[str, int]) -> Fee:
        pallet, function = name.split("::")
        if pallet not in self.weights:
            return Fee(None, None)
        cap = self.caps.get(function) if pallet == "pallet_subtensor" else None
        annotation = self.annotations[pallet].get(function)
        if annotation is None:
            return Fee(None, None)  # not a call, so nothing is billed under this name
        # Its own weight function gets the inputs measured, whatever it is given.
        own = rf"(?:T|<T as [\w:]+>)::WeightInfo::{function}\((?:[^()]|\((?:[^()]|\([^()]*\))*\))*\)"
        weights = self.weights[pallet]
        free = re.search(r"\bPays::No\s*,?\s*\)?\s*$", annotation) is not None
        try:
            weight = weights.call(function, [N(inputs[p]) for p in weights.functions[function][0]])
            return Fee(int(weights.evaluate(re.sub(own, "OWN", annotation), {"OWN": weight})), cap, free)
        except UNREADABLE:
            return Fee(None, cap, free)

    def billed(self, fee: Fee, weight: int | None) -> int | None:
        """The part of the fee that depends on the weight, in rao, if the call had this weight."""
        if fee.free:
            return 0
        known = [w for w in (weight, fee.cap) if w is not None]
        # Without a readable weight the cap alone is right only because every capped call exceeds it.
        return round(min(known) * self.rao_per_picosecond) if known else None


def annotations(source: Path) -> dict[str, str]:
    """{call: what is inside its #[pallet::weight(...)]}"""
    result = {}
    for path in sorted(source.rglob("*.rs")):
        text = re.sub(r"//[^\n]*", "", path.read_text(encoding="utf-8"))
        for match in re.finditer(r"#\[pallet::weight\(", text):
            end = closing(text, match.end())
            if call := re.compile(r"\bpub fn (\w+)").search(text, end):
                result[call[1]] = text[match.end() : end]
    return result


# --- Comparing two runtimes ---------------------------------------------------------------


class Comparison:
    def __init__(self, bench: Bench, source: Source, old: Source | None, base: Runtime, head: Runtime) -> None:
        """`old` is the base commit's source; without it, no call is kept out of the output."""
        self.bench, self.source, self.old, self.base, self.head = bench, source, old, base, head

    def comparable(self) -> list[str]:
        """The benchmarks that both runtimes ran, with the same inputs."""
        base, head = self.base.samples, self.head.samples
        return [n for n in self.head.names if head[n].times and head[n].times.keys() == base[n].times.keys()]

    def change(self, name: str, percent: float, minimum: float) -> Inputs | None:
        """The inputs with the largest relative change of the whole weight among those where it
        is at least `percent` and `minimum` picoseconds; None if there are none."""
        found = []
        for inputs in self.head.samples[name].times:
            before, after = (r.samples[name].quick(inputs)["weight"] for r in (self.base, self.head))
            difference = abs(after - before)
            if difference >= minimum and difference * 100 >= percent * before:
                found.append((difference / before, inputs))
        return max(found)[1] if found else None

    def suspects(self, recheck: int) -> set[str]:
        if recheck < RECHECKS:
            smaller = REPORT_MIN * SUSPECT / REPORT
            return {n for n in self.comparable() if self.change(n, SUSPECT, smaller) is not None}
        same_counts = lambda name: self.base.samples[name].counts == self.head.samples[name].counts
        return {n for n in self.comparable() if same_counts(n) and self.change(n, REPORT, REPORT_MIN) is not None}

    def measure(self, processes: int) -> None:
        both = [self.base, self.head]
        self.bench.sweep_all(both, processes)
        for recheck in range(RECHECKS + MORE_RECHECKS):
            suspects = self.suspects(recheck)
            if not suspects:
                break
            # No numbers here: the log is public, and some of these calls may be hidden.
            self.bench.say("measuring again what looks different")
            self.bench.sweep_again(both, suspects)

    def hidden(self, name: str) -> bool:
        """Whether the call may already have cost far more than its weight before this change."""
        if self.old is None or not existed(self.old, self.base.names, name):
            return False
        # If its benchmark did not run before, the cost now tells.
        samples = self.base.samples[name] if self.base.samples[name].times else self.head.samples[name]
        for inputs in samples.times:
            declared = declared_before(self.old, self.source, name, dict(inputs))
            if declared is None and self.old.has(name):
                return True  # Its weight is not readable here, so nobody can tell.
            if declared and underpriced(QUICK_MARGIN * samples.quick(inputs)["weight"], declared["weight"]):
                return True
        return False

    def result(self) -> dict:
        calls, small = [], 0
        comparable = set(self.comparable())
        for name in self.head.names:
            if name in comparable:
                status = "changed"
            elif name not in self.head.failed:
                status = "new"
            elif name not in self.base.failed:
                status = "broken"
            else:
                continue  # It did not run before either.
            inputs = max(self.head.samples[name].times or self.base.samples[name].times, default=())
            if status == "changed":
                changed = self.change(name, REPORT, REPORT_MIN)
                if changed is None:
                    small += self.base.samples[name].counts != self.head.samples[name].counts
                    continue
                inputs = changed
            if status != "broken" and self.hidden(name):
                continue
            call = entry(self.source, name, status, inputs)
            if status == "changed":
                call["base"] = self.base.samples[name].quick(inputs)
            if status != "broken":
                call["head"] = self.head.samples[name].quick(inputs)
            calls.append(call)
        # The format of the file has no word of its own for a benchmark that is gone.
        calls += [entry(self.source, name, "broken", ()) for name in self.removed()]
        return {"format": 1, "measured": len(self.head.names) - len(self.head.failed), "small_changes": small, "calls": calls}

    def removed(self) -> list[str]:
        now = {*self.head.names, *self.head.others}
        return [n for n in (*self.base.names, *self.base.others) if n not in now]

    def declared_changes(self) -> list[tuple[str, int, int]]:
        """(call, weight before, weight now) where weights.rs changed, at the inputs measured."""
        changes = []
        for name in self.head.names if self.old else ():
            found = []
            for inputs in self.head.samples[name].times:
                before, after = (s.declared(name, dict(inputs)) for s in (self.old, self.source))
                if before and after and before["weight"] != after["weight"]:
                    found.append((abs(after["weight"] - before["weight"]), before["weight"], after["weight"]))
            if found:
                changes.append((name, *max(found)[1:]))
        return changes


def existed(old: Source, benchmarks: list[str], name: str) -> bool:
    return name in benchmarks or old.has(name)


def declared_before(old: Source, source: Source, name: str, inputs: dict[str, int]) -> dict[str, int] | None:
    return old.declared(name, inputs) or source.declared(name, inputs)


def underpriced(cost: float, declared: int) -> bool:
    return cost >= UNDERPRICED * declared and cost >= declared + UNDERPRICED_MIN


def entry(source: Source, name: str, status: str, inputs: Inputs) -> dict:
    """A call for weights.json, without its measurements."""
    pallet, function = name.split("::")
    at = dict(inputs)
    declared, fee = source.declared(name, at), source.fee(name, at)
    return {
        "pallet": pallet, "function": function,
        # A pallet that is gone has no folder; its name tells the usual one.
        "file": str(source.pallets.get(pallet, Path("pallets", pallet.removeprefix("pallet_").replace("_", "-"))) / "src/weights.rs"),
        "status": status, "at": at, "base": None, "head": None,
        "declared": declared,
        "fee": {"before": source.billed(fee, fee.weight), "after": None, "capped": fee.cap is not None and not fee.free},
        "exact": False, "values": None,
    }  # fmt: skip


# --- Exact numbers ------------------------------------------------------------------------


def function_text(text: str, name: str) -> tuple[list[str], str]:
    """(the lines of the comment above, the body) of a function in a generated weights.rs."""
    text = text[text.index("for SubstrateWeight<T>") :]
    start = re.search(rf"\n\tfn {name}\(", text)
    if start is None:
        raise RuntimeError("the generated weights do not hold a benchmark that ran")
    above = itertools.takewhile(lambda line: line.startswith("\t/// "), reversed(text[: start.start()].split("\n")))
    body = text.index("{", start.end()) + 1
    return [line.removeprefix("\t/// ") for line in above][::-1], text[body : closing(text, body)]


def values(text: str, name: str, factor: float) -> dict:
    """The numbers of one function in a generated weights.rs, times multiplied by `factor`."""
    comments, body = function_text(text, name)
    number = lambda digits: int(digits.replace("_", ""))
    result: dict = {
        "components": {}, "time": {}, "standard_error": {}, "proof": {}, "reads": {"base": 0}, "writes": {"base": 0},
        "measured_proof": {}, "storage": [],
    }  # fmt: skip
    for line in comments:
        if match := re.fullmatch(r"The range of component `(\w+)` is `\[([\d_]+), ([\d_]+)\]`\.", line):
            result["components"][match[1]] = [number(match[2]), number(match[3])]
        else:
            result["storage"].append(line)
    measured = re.search(r"Measured:\s+`(\d+)((?: \+ \w+ \* \(\d+ ±[\d_]+\))*)`", body)
    if measured:
        slopes = {n: number(v) for n, v in re.findall(r"(\w+) \* \((\d+)", measured[2])}
        result["measured_proof"] = {"base": number(measured[1]), **slopes}
    minimum = re.search(r"Minimum execution time: ([\d_]+) picoseconds", body)
    result["minimum_time"] = round(number(minimum[1]) * factor) if minimum else 0
    first = re.search(r"Weight::from_parts\(([\d_]+), ([\d_]+)\)", body)
    if first is None:
        raise RuntimeError("cannot read a generated weight function")
    result["time"]["base"], result["proof"]["base"] = round(number(first[1]) * factor), number(first[2])
    error = None
    for line in body[first.end() :].splitlines():
        if match := re.search(r"// Standard Error: ([\d_]+)", line):
            error = round(number(match[1]) * factor)
        elif match := re.search(r"Weight::from_parts\(([\d_]+), ([\d_]+)\)\.saturating_mul\((\w+)\.into", line):
            if match[1] != "0":
                result["time"][match[3]], result["standard_error"][match[3]] = round(number(match[1]) * factor), error or 0
            else:
                result["proof"][match[3]] = number(match[2])
        elif match := re.search(r"\.(reads|writes)\(\((\d+)_u64\)\.saturating_mul\((\w+)\.into", line):
            result[match[1]][match[3]] = number(match[2])
        elif match := re.search(r"\.(reads|writes)\((\d+)_u64\)", line):
            result[match[1]]["base"] = number(match[2])
    return result


def value_at(formula: dict[str, int], inputs: dict[str, int]) -> int:
    return formula["base"] + sum(slope * inputs[name] for name, slope in formula.items() if name != "base")


class Exact:
    """Measurements one at a time, as the numbers in weights.rs need them."""

    def __init__(self, bench: Bench, runtime: Runtime, out: Path) -> None:
        self.bench, self.runtime, self.out = bench, runtime, out
        (out / "generated").mkdir(parents=True, exist_ok=True)

    def measure(self, pallet: str, benchmarks: list[str]) -> tuple[str, list[str]]:
        """(the generated weights.rs, the benchmarks that do not run)"""
        path = self.out / "generated" / f"{pallet}.rs"
        path.unlink(missing_ok=True)
        # The time of a batch is small next to its noise; a median finds its slope better.
        analysis = ["--output-analysis=median-slopes"] if pallet == "pallet_subtensor_utility" else []
        done = subprocess.run(
            self.bench.command(
                self.runtime.wasm, pallet, ",".join(benchmarks), f"--steps={EXACT_INPUTS}", f"--repeat={EXACT_REPEATS}",
                "--no-storage-info", "--no-min-squares", "--no-median-slopes", "--partial-results", *analysis,
                f"--output={path}", f"--template={TEMPLATE}",
            ),
            stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, text=True, errors="replace", check=False,
        )  # fmt: skip
        failed = re.findall(r"^- \w+::(\w+)$", done.stderr, re.MULTILINE)
        if done.returncode != 0 and not failed:
            raise RuntimeError(f"a benchmark process failed:\n{done.stderr[-2000:]}")
        return path.read_text(encoding="utf-8") if path.exists() else "", failed


def cpu_model() -> str:
    model = re.search(r"^model name\s*:\s*(.*)$", Path("/proc/cpuinfo").read_text(encoding="utf-8"), re.MULTILINE)
    return model[1].strip() if model else "unknown"


def require_machine() -> None:
    if not cpu_model().startswith(CPU_MODEL):
        raise RuntimeError(f"the CPU is not an {CPU_MODEL}, for which the time factors hold")


def set_cost(source: Source, call: dict, at: dict[str, int], cost: dict[str, int]) -> None:
    """Put what a call costs, and what it would be billed for that, into a call of weights.json."""
    name = f"{call['pallet']}::{call['function']}"
    declared, fee = source.declared(name, at), source.fee(name, at)
    after = None if fee.weight is None or declared is None else fee.weight - declared["weight"] + cost["weight"]
    capped = fee.cap is not None and not fee.free and (after is None or after >= fee.cap)
    call |= {"at": at, "head": cost, "declared": declared}
    call["fee"] = {"before": source.billed(fee, fee.weight), "after": source.billed(fee, after), "capped": capped}


def hidden_exactly(old: Source, source: Source, call: dict, numbers: dict) -> bool:
    """`Comparison.hidden` again with exact numbers. These are the pull request's, so take off
    the change that the quick run saw; what is left was there before."""
    name = full_name(call)
    if not existed(old, [], name) and call["base"] is None:
        return False
    grown = call["head"]["weight"] / call["base"]["weight"] if call["base"] else 1
    for corner in itertools.product(*numbers["components"].values()):
        at = dict(zip(numbers["components"], corner))
        counts = (value_at(numbers["reads"], at), value_at(numbers["writes"], at))
        cost = totals(value_at(numbers["time"], at), counts)["weight"] / grown
        declared = declared_before(old, source, name, at)
        if declared is None and old.has(name):
            return True
        if declared and underpriced(cost, declared["weight"]):
            return True
    return False


def complete(source: Source, call: dict, numbers: dict) -> None:
    """Put exact numbers into a call of weights.json."""
    at = {n: call["at"].get(n, high) for n, (_, high) in numbers["components"].items()}
    counts = (value_at(numbers["reads"], at), value_at(numbers["writes"], at))
    set_cost(source, call, at, totals(value_at(numbers["time"], at), counts))
    call |= {"values": numbers, "exact": True}


# --- Reports ------------------------------------------------------------------------------


def shown(picoseconds: int) -> str:
    value = picoseconds / 1e9
    if value >= 999.95:
        return f"{value / 1000:.2f} s"
    if value >= 9.995:
        return f"{value:.1f} ms"
    return f"{value:.2f} ms" if value >= 0.0995 else f"{float(f'{value:.2g}'):f}".rstrip("0").rstrip(".") + " ms"


def difference(before: dict[str, int], after: dict[str, int]) -> str:
    """For example `+15%, 6 more reads`."""
    parts = [f"{after['weight'] / before['weight'] - 1:+.0%}"] if before["weight"] else []
    for thing in ("read", "write"):
        if more := after[f"{thing}s"] - before[f"{thing}s"]:
            parts.append(f"{abs(more)} {'more' if more > 0 else 'fewer'} {thing}{'s' * (abs(more) != 1)}")
    return ", ".join(parts)


def fee_text(fee: dict) -> str:
    tao = lambda rao: f"{float(f'{rao / 1e9:.2g}'):.9f}".rstrip("0").rstrip(".")
    before, after = fee["before"], fee["after"]
    if before is None:
        return "unknown"
    if fee["capped"] and after in (None, before):
        return f"{tao(before)} TAO (capped)"
    return f"{tao(before)} TAO" if after in (None, before) else f"{tao(before)} → {tao(after)} TAO"


def table(columns: str, rows: list[list[str]]) -> list[str]:
    head = [f"| {columns} |", "|" + "---|" * len(columns.split(" | "))]
    return ["", *head, *(f"| {' | '.join(row)} |" for row in rows)]


def named(title: str, names: list[str]) -> list[str]:
    return ["", f"**{title}:** " + ", ".join(f"`{n}`" for n in names)] if names else []


def failing(names: list[str], new: set[str] = frozenset()) -> list[str]:
    return ["", "**Fails:** " + ", ".join(f"`{n}`{' (new)' * (n in new)}" for n in names)] if names else []


def full_name(call: dict) -> str:
    return f"{call['pallet']}::{call['function']}"


def report(result: dict, removed: list[str], known: Callable[[str], bool], declared_changes: list[tuple[str, int, int]]) -> str:
    """`known`: whether a call existed before."""
    broken = [n for c in result["calls"] if c["status"] == "broken" and (n := full_name(c)) not in removed]
    calls = [c for c in result["calls"] if c["status"] != "broken"]
    exact = all(call["exact"] for call in calls)
    rows = []
    for call in calls:
        declared, before, after = call["declared"], call["base"], call["head"]
        # Quick and exact values are not on the same scale, so each is compared with its own kind.
        old = declared if exact else before
        details = f" ({difference(old, after)})" if old and call["status"] != "new" else " (new)"
        if call["status"] == "new" and known(full_name(call)):
            details = " (not comparable)"
        row = [f"`{full_name(call)}`", shown(declared["weight"]) if declared else "-"]
        row += [] if exact else [shown(before["weight"]) if before else "-"]
        rows.append([*row, f"**{shown(after['weight'])}**{details}", fee_text(call["fee"])])
    counts = [f"{len(calls)} of {result['measured']} changed"] if calls else []
    counts += [f"{len(broken)} failed"] if broken else []
    counts += [f"{len(removed)} removed"] if removed else []
    # A call may have been left out, and saying so would point to it. So this never says that
    # nothing changed.
    title = ", ".join(counts) or ("no measured changes to show" if result["measured"] else "same runtime")
    lines = [f"### Weights: {title}", *failing(broken), *named("Removed", removed)]
    if rows:
        lines += table("Call | Declared | Measured | Fee" if exact else "Call | Declared | Before | After | Fee", rows)
        lines += [] if exact else ["", "Exact values follow."]
    if declared_changes:
        changes = [f"`{name}` {shown(before)} → {shown(after)}" for name, before, after in declared_changes]
        lines += ["", "**Declared weight changed:** " + ", ".join(changes)]
    if result["small_changes"]:
        lines += ["", f"{result['small_changes']} smaller change{'s' * (result['small_changes'] != 1)}"]
    return "\n".join(lines) + "\n"


def check_report(
    listed: list[dict], broken: list[str], new: set[str], worse: set[str], unjudged: list[str], without: int, measured: int, compared: bool
) -> str:
    rows = []
    mark = lambda name: " (new)" if name in new else " (worse)" if name in worse else ""
    for call in listed:
        name, cost, declared = full_name(call), call["head"]["weight"], call["declared"]["weight"]
        factor = f"{cost / max(1, declared):,.1f}×"
        rows.append([f"`{name}`{mark(name)}", shown(declared), f"**{shown(cost)}**", factor, fee_text(call["fee"])])
    lines = [f"### Weights: {len(listed)} of {measured} far too low", *failing(broken, new)]
    lines += table("Call | Declared | Measured | Factor | Fee", rows) if rows else []
    lines += named("Not judged", unjudged)
    lines += ["", f"{without} without a declared weight"] if without else []
    return "\n".join(lines + ([] if compared else ["", "No earlier result."])) + "\n"


# --- Commands -----------------------------------------------------------------------------


def about(args: argparse.Namespace) -> dict:
    return {"machine": cpu_model(), **json.loads(args.about)}


def write(out: Path, result: dict, text: str) -> None:
    (out / "weights.json").write_text(json.dumps(result, indent=1) + "\n", encoding="utf-8")
    (out / "report.md").write_text(text, encoding="utf-8")


def compare(args: argparse.Namespace, bench: Bench, source: Source) -> int:
    old = Source(args.base_source) if args.base_source else None
    comparison = Comparison(bench, source, old, Runtime(args.base), Runtime(args.runtime))
    bench.list([comparison.base, comparison.head])
    if args.base.read_bytes() == args.runtime.read_bytes():
        bench.say("both runtimes are the same")
        comparison.base.names, comparison.head.names = [], []
    else:
        comparison.measure(args.workers)
    result = comparison.result() | about(args)
    known = lambda name: name in comparison.base.names or (old is not None and old.has(name))
    write(args.out, result, report(result, comparison.removed(), known, comparison.declared_changes()))
    if args.samples:
        dump = {
            side: {n: {str(dict(i)): t for i, t in s.times.items()} for n, s in runtime.samples.items()}
            for side, runtime in (("base", comparison.base), ("head", comparison.head))
        }
        args.samples.write_text(json.dumps(dump), encoding="utf-8")
    found = [c["status"] for c in result["calls"]]
    bench.say(f"shown: {found.count('changed')} changed, {found.count('new')} new, {found.count('broken')} failed or removed")
    return 1 if (comparison.head.failed & {*comparison.base.names}) - comparison.base.failed else 0


def exact(args: argparse.Namespace, bench: Bench, source: Source) -> int:
    require_machine()
    measurement = Exact(bench, Runtime(args.runtime), args.out)
    file = args.out / "weights.json"
    old = Source(args.base_source) if args.base_source else None
    bench.list([measurement.runtime])
    if args.pallets or args.calls:
        selected = set(args.pallets.split()) | set(args.calls.split())
        names = [n for n in measurement.runtime.names if n in selected or n.split("::")[0] in selected]
        unknown = selected - {*names, *(n.split("::")[0] for n in names)}
        if unknown:
            raise SystemExit(f"unknown: {' '.join(sorted(unknown))}")
        calls = [entry(source, n, "changed" if source.has(n) else "new", ()) for n in names]
        result = {"format": 1, "measured": len(names), "small_changes": 0, "calls": calls}
    else:
        result = json.loads(file.read_bytes())
    result |= about(args)
    listed = {*measurement.runtime.names, *measurement.runtime.others}
    removed = [n for c in result["calls"] if c["status"] == "broken" and (n := full_name(c)) not in listed]
    wanted: dict[str, list[dict]] = defaultdict(list)
    for call in result["calls"]:
        if call["status"] != "broken":
            wanted[call["pallet"]].append(call)
    broke, hidden = [], []
    for pallet, calls in wanted.items():
        text, failed = measurement.measure(pallet, [c["function"] for c in calls])
        for call in calls:
            if call["function"] in failed:
                call |= {"status": "broken", "base": None, "head": None}
                broke.append(call)
                continue
            numbers = values(text, call["function"], TIME_FACTOR)
            if old and hidden_exactly(old, source, call, numbers):
                hidden.append(call)
            else:
                complete(source, call, numbers)
    result["calls"] = [c for c in result["calls"] if not any(c is h for h in hidden)]
    write(args.out, result, report(result, removed, lambda name: old is not None and old.has(name), []))
    bench.say("measured one call at a time")
    return 1 if broke else 0


def check(args: argparse.Namespace, bench: Bench, source: Source) -> int:
    require_machine()
    previous = json.loads(args.previous.read_bytes()) if args.previous and args.previous.exists() else None
    runtime = Runtime(args.runtime)

    def measured(names: list[str]) -> list[dict]:
        calls = []
        for name in names:
            samples = runtime.samples[name]
            inputs = max(samples.times)
            calls.append(entry(source, name, "changed", inputs))
            set_cost(source, calls[-1], dict(inputs), samples.quick(inputs))
        return calls

    bench.list([runtime])
    bench.sweep_all([runtime], args.workers)
    ran = {n.split("::")[0] for n in runtime.names if n not in runtime.failed}
    if missing := sorted(source.pallets.keys() - ran - NOT_REGISTERED):
        raise RuntimeError(f"no benchmark ran of {', '.join(missing)}")
    names = [n for n in runtime.names if n not in runtime.failed]
    broken = sorted(runtime.failed)
    # A slow process can make a call look too expensive, so measure those near the limit again.
    near = lambda call: call["declared"] and underpriced(1.5 * call["head"]["weight"], call["declared"]["weight"])
    if suspects := {full_name(call) for call in measured(names) if near(call)}:
        bench.say(f"{len(suspects)} cost far more than their weight, or nearly")
        bench.sweep_again([runtime], suspects)
    calls = measured(names)
    far_off = lambda call: call["declared"] and underpriced(call["head"]["weight"], call["declared"]["weight"])
    listed = sorted(filter(far_off, calls), key=lambda c: c["declared"]["weight"] / c["head"]["weight"])
    new: set[str] = set()
    worse: set[str] = set()
    if previous is not None:
        factor = lambda call: call["head"]["weight"] / max(1, call["declared"]["weight"])
        before = {full_name(c): factor(c) for c in previous["calls"] if far_off(c)}
        new = {full_name(c) for c in listed} - before.keys()
        new |= set(broken) - set(previous["broken"])
        worse = {n for c in listed if (n := full_name(c)) in before and factor(c) >= WORSE * before[n]}
    unread = [full_name(c) for c in calls if not c["declared"]]
    unjudged = [n for n in unread if source.has(n)]
    write(
        args.out,
        {"format": 1, "measured": len(calls), "calls": calls, "broken": broken} | about(args),
        check_report(
            listed, broken, new, worse, unjudged, len(unread) - len(unjudged), len(calls), previous is not None
        ),
    )
    bench.say(f"{len(listed)} cost far more than their weight, {len(broken)} do not run, {len(new)} of these are new, {len(worse)} worse")
    return 1 if new or worse else 0


def main() -> int:
    parser = argparse.ArgumentParser(usage=__doc__[__doc__.index("    weights.py") : __doc__.index("`compare`")].strip())
    parser.add_argument("command", choices=("compare", "exact", "check"))
    parser.add_argument("--node", type=Path, required=True)
    parser.add_argument("--runtime", type=Path, required=True)
    parser.add_argument("--base", type=Path, help="the base commit's runtime (compare)")
    parser.add_argument("--out", type=Path, required=True)
    parser.add_argument("--workers", type=int, default=16, help="processes at a time (compare, check)")
    parser.add_argument("--base-source", type=Path, help="the base commit's files (compare, exact); needed for public output")
    parser.add_argument("--private", action="store_true", help="name also the calls that were underpriced already (compare, exact)")
    parser.add_argument("--samples", type=Path, help="write all times to this file (compare)")
    parser.add_argument("--pallets", default="", help="names separated by spaces (exact)")
    parser.add_argument("--calls", default="", help="pallet::function, separated by spaces (exact)")
    parser.add_argument("--previous", type=Path, help="weights.json of an earlier run; may be missing (check)")
    parser.add_argument("--about", default="{}", help="JSON object to add to weights.json, such as the commits")
    args = parser.parse_args()
    if (args.command == "compare") != (args.base is not None):
        parser.error("--base belongs to compare, which needs it")
    least = 2 if args.command == "compare" else 1  # one per runtime
    if args.workers < least:
        parser.error(f"{args.command} needs --workers {least} or more")
    selection = args.pallets or args.calls
    if args.command != "check" and not selection and args.private == (args.base_source is not None):
        parser.error("give either --base-source or --private")
    if selection and args.base_source:
        parser.error("a selection of calls is only for private output")
    args.out.mkdir(parents=True, exist_ok=True)
    source = Source()
    bench = Bench(args.node, args.out.parent / f"{args.out.name}-work", source.pallets)
    return {"compare": compare, "exact": exact, "check": check}[args.command](args, bench, source)


if __name__ == "__main__":
    sys.exit(main())
