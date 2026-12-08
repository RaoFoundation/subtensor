import asyncio
import json
from types import SimpleNamespace

import pytest
from typer.testing import CliRunner

from bittensor.cli.commands import wallet
from bittensor.cli.main import app


def _compact_u32(value: int) -> bytes:
    if value < 1 << 6:
        return bytes([value << 2])
    if value < 1 << 14:
        return ((value << 2) | 1).to_bytes(2, "little")
    return ((value << 2) | 2).to_bytes(4, "little")


def _encoded_authority(scheme: int, public_len: int) -> bytes:
    # Canonical derived enum SCALE for PqAuthorityId::Pq { scheme, public }:
    # 0x01 || scheme_u8 || Compact<u32>(public_len) || public_bytes.
    return bytes([0x01, scheme]) + _compact_u32(public_len) + bytes(public_len)


def _encoded_response(scheme, public_len, signature_len):
    authority = _encoded_authority(scheme, public_len)
    proof_prefix = _compact_u32(signature_len)
    return (
        "0x"
        + (
            authority
            + authority
            + proof_prefix
            + bytes(signature_len)
            + proof_prefix
            + bytes(signature_len)
        ).hex()
    )


TEST_ACCOUNT = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"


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
        assert params == [None, scheme, TEST_ACCOUNT]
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
    result = CliRunner().invoke(
        app, ["wallet", "authority-keys", "--account", TEST_ACCOUNT, "--type", scheme]
    )
    assert result.exit_code == 0, result.output
    fields = json.loads(result.output)
    assert fields["account"] == TEST_ACCOUNT
    assert fields["type"] == scheme
    expected_authority_len = 2 + len(_compact_u32(public_len)) + public_len
    assert len(bytes.fromhex(fields["aura"][2:])) == expected_authority_len
    assert len(bytes.fromhex(fields["grandpa"][2:])) == expected_authority_len
    assert bytes.fromhex(fields["aura"][2:])[:2] == bytes([0x01, scheme_id])
    assert len(bytes.fromhex(fields["aura_proof_of_possession"][2:])) == signature_len


def test_authority_cli_rejects_account_migration_types():
    result = CliRunner().invoke(
        app, ["wallet", "authority-keys", "--account", TEST_ACCOUNT, "--type", "ml-dsa"]
    )
    assert result.exit_code == 2
    assert "--type must be" in result.output


def test_authority_cli_rejects_empty_suri_and_missing_account():
    missing = CliRunner().invoke(app, ["wallet", "authority-keys", "--type", "ml-dsa-44"])
    assert missing.exit_code == 2
    empty_suri = CliRunner().invoke(
        app,
        [
            "wallet",
            "authority-keys",
            "--account",
            TEST_ACCOUNT,
            "--type",
            "ml-dsa-44",
            "--suri",
            "",
        ],
    )
    assert empty_suri.exit_code == 2
    assert "cannot be empty" in empty_suri.output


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
        [
            "wallet",
            "authority-keys",
            "--account",
            TEST_ACCOUNT,
            "--type",
            "ml-dsa-44",
            "--suri-stdin",
        ],
        input="//ValidatorSecret\n",
    )
    assert result.exit_code == 0, result.output
    assert seen["params"] == ["//ValidatorSecret", "ml-dsa-44", TEST_ACCOUNT]
    assert seen["fallback_endpoints"] == "none"
    # Restored after command completes.
    assert context.fallback_endpoints == "wss://fallback.example"

    # Non-loopback unencrypted ws:// with a secret SURI must be refused.
    context.network = "ws://validator.example:9944"
    remote_result = CliRunner().invoke(
        app,
        [
            "wallet",
            "authority-keys",
            "--account",
            TEST_ACCOUNT,
            "--type",
            "ml-dsa-44",
            "--suri-stdin",
        ],
        input="//ValidatorSecret\n",
    )
    assert remote_result.exit_code == 1
    assert "unencrypted non-loopback" in remote_result.output


def test_authority_cli_rejects_legacy_0x80_wire_format(monkeypatch):
    # Obsolete wire format used a single tag byte (0x80 | scheme) without 0x01 + Compact(len).
    obsolete = "0x" + (bytes([0x82]) + bytes(1312) + bytes([0x82]) + bytes(1312)).hex()

    async def rpc_request(method, params):
        return obsolete

    def run(generate):
        client = SimpleNamespace(
            _substrate=SimpleNamespace(raw=SimpleNamespace(rpc_request=rpc_request))
        )
        return asyncio.run(generate(client))

    errors = []
    context = SimpleNamespace(
        network="ws://127.0.0.1:9944",
        run=run,
        output=SimpleNamespace(
            json_mode=True,
            detail=lambda *a, **kw: None,
            error=lambda msg, **kw: errors.append(msg),
        ),
    )
    monkeypatch.setattr(wallet, "ctx_of", lambda ctx: context)
    result = CliRunner().invoke(
        app, ["wallet", "authority-keys", "--account", TEST_ACCOUNT, "--type", "ml-dsa-44"]
    )
    assert result.exit_code == 1
    assert any("unexpected authority scheme" in msg or "malformed" in msg for msg in errors)


def test_rpc_session_redacts_sensitive_error_responses_in_debug_logs(caplog):
    import logging

    from bittensor._transport.rpc import RpcSession, _Pending, _redacted_response_for_log

    secret_uri = "bottom drive obey lake curtain smoke basket hold race lonely fit walk//secret"
    err_frame = {
        "jsonrpc": "2.0",
        "id": 7,
        "error": {"code": -32000, "message": f"invalid secret URI: {secret_uri}"},
    }
    redacted = _redacted_response_for_log(err_frame, {7})
    assert secret_uri not in json.dumps(redacted)
    assert redacted["error"] == {"code": -32000, "message": "<redacted>"}
    # Unrelated request IDs are untouched.
    other = _redacted_response_for_log({**err_frame, "id": 8}, {7})
    assert other["error"]["message"] == err_frame["error"]["message"]

    # End-to-end _pump debug log check for a pending author_generatePqConsensusKeys request.
    class FakeWs:
        def __init__(self, frames):
            self._frames = list(frames)

        async def recv(self):
            if self._frames:
                return self._frames.pop(0)
            raise EOFError("done")

    session = RpcSession("ws://127.0.0.1:9944")

    async def exercise():
        fut = asyncio.get_running_loop().create_future()
        pending = _Pending(
            future=fut,
            frame={
                "jsonrpc": "2.0",
                "id": 7,
                "method": "author_generatePqConsensusKeys",
                "params": [secret_uri, "ml-dsa-44"],
            },
        )
        pending.sent = True
        session._pending[7] = pending
        session._ws = FakeWs([json.dumps(err_frame)])
        await session._pump()
        return await fut

    with caplog.at_level(logging.DEBUG, logger="bittensor.transport.raw_websocket"):
        result = asyncio.run(exercise())
    assert result["id"] == 7
    assert any("WEBSOCKET_RECEIVE>" in rec.message for rec in caplog.records)
    assert all(secret_uri not in rec.message for rec in caplog.records)
