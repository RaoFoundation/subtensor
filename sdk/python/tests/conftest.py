"""Shared golden-fixture access for the offline transport tests, and a cached
btcli command tree for the CLI tests.

The fixture is a corpus recorded from a live localnet (see record_golden.py);
``golden_codec()`` rebuilds the codec purely from the raw metadata bytes it
embeds, so every consumer decodes against the exact runtime the vectors were
recorded under — no node needed.
"""

from __future__ import annotations

import json
import os
from functools import lru_cache
from pathlib import Path

import pytest
import typer.testing

from bittensor._transport.codec import RuntimeCodec, strip_option_opaque_metadata

# btcli takes option defaults from its config when it is imported, so the tests
# name one before any of them imports it, never the user's own.
os.environ["BTCLI_CONFIG"] = "/nonexistent/btcli.json"

# CliRunner builds an app's whole command tree again on every invoke: ~0.4 s for
# btcli, over ~2000 invokes. The tree is read-only, so build it once per app.
typer.testing._get_command = lru_cache(maxsize=None)(typer.testing._get_command)


def pytest_addoption(parser):
    parser.addoption(
        "--part",
        default="1/1",
        metavar="INDEX/COUNT",
        help="run every COUNT-th collected test, starting with the INDEX-th",
    )


def pytest_collection_modifyitems(config, items):
    # Neighbouring tests cost about the same, so dealing them out in turn keeps
    # the parts equally long, and every test belongs to exactly one part.
    index, count = map(int, config.getoption("--part").split("/"))
    if not 1 <= index <= count:
        raise pytest.UsageError("--part needs 1 <= INDEX <= COUNT")
    config.hook.pytest_deselected(
        items=[item for n, item in enumerate(items) if n % count != index - 1]
    )
    items[:] = items[index - 1 :: count]


GOLDEN_FIXTURE = Path(__file__).parent / "fixtures" / "golden.json"


@lru_cache(maxsize=1)
def golden() -> dict:
    return json.loads(GOLDEN_FIXTURE.read_text())


@lru_cache(maxsize=1)
def golden_codec() -> RuntimeCodec:
    g = golden()
    inner = strip_option_opaque_metadata(bytes.fromhex(g["metadata"]["v15_hex"][2:]))
    assert inner is not None
    return RuntimeCodec(
        inner,
        spec_version=g["network"]["spec_version"],
        transaction_version=g["network"]["transaction_version"],
        spec_name="node-subtensor",
        ss58_format=g["network"]["ss58_format"],
    )
