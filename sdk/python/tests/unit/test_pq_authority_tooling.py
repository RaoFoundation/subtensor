import asyncio
import json
from types import SimpleNamespace

import pytest
from typer.testing import CliRunner

from bittensor.cli.commands import wallet
from bittensor.cli.main import app


def _encoded_response(scheme, public_len, signature_len):
    proof_prefix = (
        ((signature_len << 2) | 1).to_bytes(2, "little")
        if signature_len < 1 << 14
        else ((signature_len << 2) | 2).to_bytes(4, "little")
    )
    return (
        "0x"
        + (
            bytes([0x80 + scheme])
            + bytes(public_len)
            + bytes([0x80 + scheme])
            + bytes(public_len)
            + proof_prefix
            + bytes(signature_len)
            + proof_prefix
            + bytes(signature_len)
        ).hex()
    )


@pytest.mark.parametrize(
    ("scheme", "scheme_id", "public_len", "signature_len"),
    [
        ("ml-dsa-44", 2, 1312, 2420),
        ("ml-dsa-65", 3, 1952, 3309),
        ("ml-dsa-87", 4, 2592, 4627),
        ("slh-dsa-shake-128s", 1, 32, 7856),
    ],
)
def test_authority_cli_accepts_all_schemes(
    monkeypatch, scheme, scheme_id, public_len, signature_len
):
    async def rpc_request(method, params):
        assert method == "author_generatePqConsensusKeys"
        assert params == [None, scheme]
        return _encoded_response(scheme_id, public_len, signature_len)

    def run(generate):
        client = SimpleNamespace(
            _substrate=SimpleNamespace(raw=SimpleNamespace(rpc_request=rpc_request))
        )
        return asyncio.run(generate(client))

    context = SimpleNamespace(
        network="ws://127.0.0.1:9944",
        run=run,
        output=SimpleNamespace(
            json_mode=True,
            detail=lambda title, fields: print(json.dumps(fields)),
            error=lambda *args, **kwargs: None,
        ),
    )
    monkeypatch.setattr(wallet, "ctx_of", lambda ctx: context)
    result = CliRunner().invoke(app, ["wallet", "authority-keys", "--type", scheme])
    assert result.exit_code == 0, result.output
    fields = json.loads(result.output)
    assert fields["type"] == scheme
    assert len(bytes.fromhex(fields["aura"][2:])) == public_len + 1
    assert len(bytes.fromhex(fields["aura_proof_of_possession"][2:])) == signature_len


def test_authority_cli_rejects_account_migration_types():
    result = CliRunner().invoke(app, ["wallet", "authority-keys", "--type", "ml-dsa"])
    assert result.exit_code == 2
    assert "--type must be" in result.output


def test_authority_error_description_documents_all_four_pq_schemes():
    from bittensor.error_descriptions.admin_utils import DESCRIPTIONS

    desc = DESCRIPTIONS["InvalidSlhProofOfPossession"]
    for length in ("2,420", "3,309", "4,627", "7,856"):
        assert length in desc


def test_authority_cli_supports_suri_stdin_pins_endpoints_and_blocks_cleartext_remote(monkeypatch):
    seen = {}

    async def rpc_request(method, params):
        seen["params"] = params
        return _encoded_response(2, 1312, 2420)

    def run(generate):
        seen["fallback_endpoints"] = context.fallback_endpoints
        client = SimpleNamespace(
            _substrate=SimpleNamespace(raw=SimpleNamespace(rpc_request=rpc_request))
        )
        return asyncio.run(generate(client))

    context = SimpleNamespace(
        network="ws://127.0.0.1:9944",
        fallback_endpoints="wss://fallback.example",
        archive_endpoints="wss://archive.example",
        retry_forever=True,
        run=run,
        output=SimpleNamespace(
            json_mode=True,
            detail=lambda title, fields: print(json.dumps(fields)),
            error=lambda msg, **kw: print(msg),
        ),
    )
    monkeypatch.setattr(wallet, "ctx_of", lambda ctx: context)
    result = CliRunner().invoke(
        app,
        ["wallet", "authority-keys", "--type", "ml-dsa-44", "--suri-stdin"],
        input="//ValidatorSecret\n",
    )
    assert result.exit_code == 0, result.output
    assert seen["params"] == ["//ValidatorSecret", "ml-dsa-44"]
    assert seen["fallback_endpoints"] == "none"
    # Restored after command completes.
    assert context.fallback_endpoints == "wss://fallback.example"

    # Non-loopback unencrypted ws:// with a secret SURI must be refused.
    context.network = "ws://validator.example:9944"
    remote_result = CliRunner().invoke(
        app,
        ["wallet", "authority-keys", "--type", "ml-dsa-44", "--suri-stdin"],
        input="//ValidatorSecret\n",
    )
    assert remote_result.exit_code == 1
    assert "unencrypted non-loopback" in remote_result.output
