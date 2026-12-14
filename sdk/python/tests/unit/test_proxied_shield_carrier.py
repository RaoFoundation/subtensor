"""Proxied Shield carriers: ``Proxy.proxy(real, MevShield.submit_encrypted(ct))``.

The runtime accepts a carrier at the top level or wrapped in exactly one
``Proxy.proxy``. The proxied form dispatches the carrier as the real account, so
the real's ``RealPaysFee`` opt-in can cover the carrier fee.
"""

from __future__ import annotations

from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from bittensor._transport.extrinsics import shielded_ciphertext_size
from bittensor.balance import Balance
from bittensor.client import Client
from bittensor.intents.transfer import Transfer
from bittensor.shielding import compose_shield_carrier, shield_carrier_fee_payer
from bittensor.sp_core import Keypair
from tests.harness.fake_substrate import FakeSubstrate
from tests.harness.samples import ALICE, BOB, dev_wallet
from tests.unit import test_cli
from tests.unit.test_shield_fee import connection, inner_bytes

fake = test_cli.fake
wallet_dir = test_cli.wallet_dir


def seed_zero_delay_proxy(
    substrate: FakeSubstrate,
    *,
    real: str,
    delegate: str,
    proxy_type: str = "Any",
    delay: int = 0,
) -> None:
    """Seed ``Proxy.Proxies`` so fee-payer preview mirrors runtime sponsorship."""
    substrate.seed(
        "Proxy",
        "Proxies",
        [real],
        ([{"delegate": delegate, "proxy_type": proxy_type, "delay": delay}], 0),
    )


@pytest.fixture()
def substrate() -> FakeSubstrate:
    fake = FakeSubstrate()
    fake.mev_key = b"\x01" * 32
    return fake


@pytest.fixture()
def client(substrate: FakeSubstrate) -> Client:
    return Client("local", substrate=substrate)


@pytest.fixture(autouse=True)
def fixed_ciphertext(monkeypatch):
    monkeypatch.setattr(
        "bittensor.executor._core.encrypt_mlkem768",
        lambda pubkey, plaintext, include_key_hash=True: b"ciphertext",
    )


def _pair(call):
    return (call.module, call.function)


async def test_helper_composes_top_level_and_single_proxy_carriers(substrate):
    top = await compose_shield_carrier(substrate, b"ct")
    assert _pair(top) == ("MevShield", "submit_encrypted")
    assert top.params == {"ciphertext": b"ct"}

    proxied = await compose_shield_carrier(substrate, b"ct", real=BOB, proxy_type="Staking")
    assert _pair(proxied) == ("Proxy", "proxy")
    assert proxied.params["real"] == BOB
    assert proxied.params["force_proxy_type"] == "Staking"
    assert _pair(proxied.params["call"]) == ("MevShield", "submit_encrypted")
    assert proxied.params["call"].params == {"ciphertext": b"ct"}


async def test_helper_rejects_proxy_type_without_real_and_unknown_types(substrate):
    with pytest.raises(ValueError, match="requires real"):
        await compose_shield_carrier(substrate, b"ct", proxy_type="Staking")
    with pytest.raises(ValueError):
        await compose_shield_carrier(substrate, b"ct", real=BOB, proxy_type="NotAProxyType")


async def test_proxied_carrier_wraps_carrier_and_keeps_inner_proxy(client, substrate, monkeypatch):
    """The delegate signs both: the carrier at nonce, the inner proxy at nonce + 1."""
    wallet = dev_wallet()
    delegate = wallet.coldkey.ss58_address
    signed: list = []
    original_sign = substrate.sign_extrinsic

    async def capture_sign(call, keypair, **options):
        signed.append((call, keypair.ss58_address, options["nonce"], options["period"]))
        return await original_sign(call, keypair, **options)

    monkeypatch.setattr(substrate, "sign_extrinsic", capture_sign)
    start = substrate._nonces[delegate]

    result = await client.submit_shielded(
        Transfer(dest_ss58=BOB, amount_tao=1.0),
        wallet,
        proxy_for=BOB,
        proxy_type="Transfer",
        proxied_carrier=True,
    )

    assert result.success
    assert result.data["shielded"] is True
    assert result.data["shield_carrier_real"] == BOB

    [(inner, inner_signer, inner_nonce, inner_period)] = signed
    assert _pair(inner) == ("Proxy", "proxy")
    assert inner.params["real"] == BOB
    assert inner.params["force_proxy_type"] == "Transfer"
    assert inner.params["call"].module == "Balances"
    assert (inner_signer, inner_nonce, inner_period) == (delegate, start + 1, 8)

    [(outer, outer_signer, options)] = substrate.submissions
    assert outer_signer == delegate
    assert (options["nonce"], options["period"]) == (start, 8)
    assert _pair(outer) == ("Proxy", "proxy")
    assert outer.params["real"] == BOB
    assert outer.params["force_proxy_type"] == "Transfer"
    carrier = outer.params["call"]
    assert _pair(carrier) == ("MevShield", "submit_encrypted")
    assert carrier.params == {"ciphertext": b"ciphertext"}


async def test_default_carrier_stays_top_level(client, substrate):
    result = await client.submit_shielded(
        Transfer(dest_ss58=BOB, amount_tao=1.0), dev_wallet(), proxy_for=BOB
    )
    assert result.success
    assert "shield_carrier_real" not in result.data
    assert _pair(substrate.last_call) == ("MevShield", "submit_encrypted")


async def test_proxied_carrier_requires_proxy_for(client, substrate):
    with pytest.raises(ValueError, match="proxied_carrier requires proxy_for"):
        await client.submit_shielded(
            Transfer(dest_ss58=BOB, amount_tao=1.0), dev_wallet(), proxied_carrier=True
        )
    assert substrate.submissions == []


async def test_proxied_carrier_is_quoted_with_its_proxy_wrapper(client, substrate):
    quoted: list = []

    async def capture_fee(call, keypair, *, period=None):
        quoted.append(call)
        return Balance.from_rao(1)

    substrate.estimate_fee = capture_fee
    await client.submit_shielded(
        Transfer(dest_ss58=BOB, amount_tao=1.0),
        dev_wallet(),
        proxy_for=BOB,
        proxied_carrier=True,
    )
    carriers = [call for call in quoted if _pair(call) == ("Proxy", "proxy")]
    assert any(_pair(call.params["call"]) == ("MevShield", "submit_encrypted") for call in carriers)


async def test_rpc_quote_wraps_dummy_carrier_in_proxy():
    """The fee RPC sees the proxied carrier at the size the real one will have."""
    key = Keypair.create_from_seed(bytes([41]) * 32, 1)
    conn, codec, public = connection(key)
    real = Keypair.create_from_seed(bytes([42]) * 32, 1).ss58_address
    call = codec.compose_call("System", "remark", {"remark": b"proxied shield call"})
    conn.get_payment_info = AsyncMock(return_value={"partial_fee": 17})

    info = await conn.get_shielded_payment_info(
        call, public, period=8, carrier_real=real, carrier_proxy_type="Staking"
    )

    assert info == {"partial_fee": 17}
    size = shielded_ciphertext_size(len(inner_bytes(codec, call, key, 64)))
    carrier = codec.compose_call("MevShield", "submit_encrypted", {"ciphertext": bytes(size)})
    expected = codec.compose_call(
        "Proxy", "proxy", {"real": real, "force_proxy_type": "Staking", "call": carrier}
    )
    sent = conn.get_payment_info.call_args.args[0]
    assert bytes(sent.data) == bytes(expected.data)
    assert conn.get_payment_info.call_args.kwargs == {"nonce": 63, "era": {"period": 8}}
    public.sign.assert_not_called()


async def test_client_forwards_carrier_real_to_the_quote():
    substrate = SimpleNamespace(
        compose=AsyncMock(side_effect=lambda call: call),
        estimate_shielded_carrier_fee=AsyncMock(return_value=Balance.from_rao(5)),
    )
    key = Keypair.create_from_seed(bytes([41]) * 32, 1)
    client = Client("local", substrate=substrate)
    fee = await client.estimate_shielded_carrier_fee(
        key, ("System", "remark", {}), carrier_real=BOB, carrier_proxy_type="Staking"
    )
    assert fee == Balance.from_rao(5)
    kwargs = substrate.estimate_shielded_carrier_fee.call_args.kwargs
    assert kwargs == {"period": 8, "carrier_real": BOB, "carrier_proxy_type": "Staking"}


# -- execute / plan / submit_call ------------------------------------------------


def _assert_proxied_carrier(call, real):
    assert _pair(call) == ("Proxy", "proxy")
    assert call.params["real"] == real
    assert _pair(call.params["call"]) == ("MevShield", "submit_encrypted")


async def test_execute_shielded_forwards_proxied_carrier(client, substrate):
    result = await client.execute(
        Transfer(dest_ss58=BOB, amount_tao=1.0),
        dev_wallet(),
        proxy_for=BOB,
        shielded=True,
        proxied_carrier=True,
        wait_for_finalization=False,
    )
    assert result.success
    _assert_proxied_carrier(substrate.last_call, BOB)


async def test_execute_plan_route_forwards_proxied_carrier(client, substrate, monkeypatch):
    """A plan that selects Shield by default (registration) keeps the proxied carrier."""
    monkeypatch.setattr(
        "bittensor.executor.registration_shield_default", AsyncMock(return_value=True)
    )
    result = await client.execute(
        Transfer(dest_ss58=BOB, amount_tao=1.0),
        dev_wallet(),
        proxy_for=BOB,
        proxied_carrier=True,
        wait_for_finalization=False,
    )
    assert result.success
    _assert_proxied_carrier(substrate.last_call, BOB)


async def test_execute_clear_route_ignores_proxied_carrier(client, substrate):
    result = await client.execute(
        Transfer(dest_ss58=BOB, amount_tao=1.0),
        dev_wallet(),
        proxy_for=BOB,
        shielded=False,
        proxied_carrier=True,
    )
    assert result.success
    assert _pair(substrate.last_call) == ("Proxy", "proxy")
    assert _pair(substrate.last_call.params["call"]) == ("Balances", "transfer_keep_alive")


@pytest.mark.parametrize("method", ["execute", "plan", "preflight"])
async def test_proxied_carrier_without_proxy_for_is_refused(client, method):
    with pytest.raises(ValueError, match="proxied_carrier requires proxy_for"):
        await getattr(client, method)(
            Transfer(dest_ss58=BOB, amount_tao=1.0),
            dev_wallet(),
            shielded=True,
            proxied_carrier=True,
        )


@pytest.mark.parametrize("consent", [False, True])
async def test_plan_and_preflight_name_the_carrier_fee_payer(client, substrate, consent):
    delegate = dev_wallet().coldkey.ss58_address
    if consent:
        substrate.seed("Proxy", "RealPaysFeeConsentV1", [BOB, delegate], ())
        seed_zero_delay_proxy(substrate, real=BOB, delegate=delegate)
    payer = BOB if consent else delegate
    expected = f"Proxy.proxy as {BOB}; carrier fee paid by {payer}"
    options = {"proxy_for": BOB, "shielded": True, "proxied_carrier": True}
    intent = Transfer(dest_ss58=BOB, amount_tao=1.0)

    preflight = await client.preflight(intent, dev_wallet(), **options)
    assert ("Shield carrier", expected) in preflight.facts
    plan = await client.plan(intent, dev_wallet(), **options)
    assert plan.shielded
    assert f"shield carrier: {expected}" in plan.effects


async def test_real_paying_carrier_needs_free_tao(client, substrate):
    delegate = dev_wallet().coldkey.ss58_address
    substrate.seed("Proxy", "RealPaysFeeConsentV1", [BOB, delegate], ())
    seed_zero_delay_proxy(substrate, real=BOB, delegate=delegate)
    substrate.seed("System", "Account", [BOB], {"data": {"free": 0}})
    preflight = await client.preflight(
        Transfer(dest_ss58=BOB, amount_tao=1.0),
        dev_wallet(),
        proxy_for=BOB,
        shielded=True,
        proxied_carrier=True,
    )
    assert any("under RealPaysFee" in block for block in preflight.blocks)


async def test_submit_call_wraps_carrier_for_carrier_real(client, substrate):
    from bittensor import calls

    result = await client.submit_call(
        calls.System.remark(remark=b"hi"),
        dev_wallet(),
        shielded=True,
        carrier_real=BOB,
        carrier_proxy_type="Any",
        wait_for_finalization=False,
    )
    assert result.success
    _assert_proxied_carrier(substrate.last_call, BOB)
    assert substrate.last_call.params["force_proxy_type"] == "Any"


async def test_submit_call_carrier_real_requires_shield(client, substrate):
    from bittensor import calls

    with pytest.raises(ValueError, match="requires shielded=True"):
        await client.submit_call(
            calls.System.remark(remark=b"hi"), dev_wallet(), shielded=None, carrier_real=BOB
        )
    with pytest.raises(ValueError, match="carrier_proxy_type requires carrier_real"):
        await client.submit_call(
            calls.System.remark(remark=b"hi"),
            dev_wallet(),
            shielded=True,
            carrier_proxy_type="Any",
        )
    assert substrate.submissions == []


# -- CLI --------------------------------------------------------------------------


def _shield_ready(chain: FakeSubstrate) -> None:
    chain.mev_key = bytes(1184)
    chain.seed("MevShield", "NextKey", [], chain.mev_key)
    chain.seed_default("System", "Account", {"data": {"free": 10**13, "frozen": 0}})


def _btcli(*args: str):
    from typer.testing import CliRunner

    from bittensor.cli.main import app

    return CliRunner().invoke(app, ["--yes", "--json", "--network", "local", *args])


_TRANSFER = ("wallet", "transfer", "--dest", BOB, "--amount", "1")


def test_cli_proxied_carrier_wraps_the_carrier(fake):
    _shield_ready(fake)
    result = _btcli(*_TRANSFER, "--proxy-for", ALICE, "--mev-shield", "--proxied-carrier")
    assert result.exit_code == 0, result.output
    _assert_proxied_carrier(fake.last_call, ALICE)
    carrier = fake.last_call.params["call"]
    assert carrier.params == {"ciphertext": b"ciphertext"}


def test_cli_default_shielded_proxy_keeps_top_level_carrier(fake):
    _shield_ready(fake)
    result = _btcli(*_TRANSFER, "--proxy-for", ALICE, "--mev-shield")
    assert result.exit_code == 0, result.output
    assert _pair(fake.last_call) == ("MevShield", "submit_encrypted")


def test_cli_proxied_carrier_requires_proxy_for(fake):
    _shield_ready(fake)
    result = _btcli(*_TRANSFER, "--mev-shield", "--proxied-carrier")
    assert result.exit_code == 2, result.output
    assert "--proxied-carrier requires --proxy-for" in result.output
    assert fake.submissions == []


def test_cli_raw_call_proxied_carrier(fake, monkeypatch):
    from bittensor.executor import Executor
    from tests.harness.fake_substrate import success_result

    _shield_ready(fake)
    encrypt = AsyncMock(return_value=success_result())
    monkeypatch.setattr(Executor, "_submit_encrypted_call", encrypt)
    result = _btcli(
        "call",
        "System.remark",
        "--args",
        '{"remark": "0x01"}',
        "--proxy-for",
        ALICE,
        "--force-proxy-type",
        "Any",
        "--mev-shield",
        "--proxied-carrier",
    )
    assert result.exit_code == 0, result.output
    encrypt.assert_awaited_once()
    inner = encrypt.await_args.args[0]
    assert _pair(inner) == ("Proxy", "proxy")
    assert inner.params["real"] == ALICE
    kwargs = encrypt.await_args.kwargs
    assert (kwargs["carrier_real"], kwargs["carrier_proxy_type"]) == (ALICE, "Any")


def test_cli_raw_call_proxied_carrier_requires_proxy_for(fake):
    _shield_ready(fake)
    result = _btcli(
        "call", "System.remark", "--args", '{"remark": "0x01"}', "--mev-shield", "--proxied-carrier"
    )
    assert result.exit_code == 2, result.output
    assert fake.submissions == []


def test_confirm_facts_show_the_proxied_carrier():
    from bittensor.cli.context import AppContext

    ctx = AppContext.__new__(AppContext)
    ctx.multisig_wallet_name = None
    ctx.wallet_name = "me"
    ctx.signer_backend = None
    ctx.uses_external_signer = lambda: False
    ctx._multisig_route = lambda intent: None
    facts = ctx._confirm_facts(None, proxy_for=ALICE, shield=True, proxied_carrier=True)
    assert ("shield carrier", f"via proxy for {ALICE}") in facts
    facts = ctx._confirm_facts(None, proxy_for=ALICE, shield=False, proxied_carrier=True)
    assert all(label != "shield carrier" for label, _ in facts)


async def test_real_paying_carrier_requires_required_free_plus_carrier_fee(
    client, substrate, monkeypatch
):
    from bittensor.intents.base import IntentPreflight

    delegate = dev_wallet().coldkey.ss58_address
    substrate.seed("Proxy", "RealPaysFeeConsentV1", [BOB, delegate], ())
    seed_zero_delay_proxy(substrate, real=BOB, delegate=delegate)
    reserve = Balance.from_rao(1_000_000_000)

    async def fake_preflight(self, intent, wallet, **kwargs):
        return IntentPreflight(effects=[], warnings=[], blocks=[], required_free=reserve)

    monkeypatch.setattr(type(client._executor), "_preflight", fake_preflight)
    carrier_fee = await client.estimate_shielded_carrier_fee(
        dev_wallet().coldkeypub,
        ("Balances", "transfer_keep_alive", {"dest": BOB, "value": 1}),
        carrier_real=BOB,
    )
    assert carrier_fee.rao > 0

    substrate.seed("System", "Account", [BOB], {"data": {"free": reserve.rao}})
    blocked = await client.preflight(
        Transfer(dest_ss58=BOB, amount_tao=1.0),
        dev_wallet(),
        proxy_for=BOB,
        shielded=True,
        proxied_carrier=True,
    )
    assert blocked.required_free == reserve + carrier_fee
    assert any(
        BOB in block and "under RealPaysFee" in block and "reserve" in block
        for block in blocked.blocks
    )

    substrate.seed("System", "Account", [BOB], {"data": {"free": (reserve + carrier_fee).rao}})
    allowed = await client.preflight(
        Transfer(dest_ss58=BOB, amount_tao=1.0),
        dev_wallet(),
        proxy_for=BOB,
        shielded=True,
        proxied_carrier=True,
    )
    assert allowed.blocks == []


def test_cli_shield_fee_preflight_names_real_account_on_shortfall(fake, wallet_dir):
    from bittensor import wallets

    _shield_ready(fake)
    signer = wallets.open_wallet(test_cli._WALLET_NAME, path=wallet_dir).coldkeypub.ss58_address
    fake.seed("Proxy", "RealPaysFeeConsentV1", [ALICE, signer], ())
    seed_zero_delay_proxy(fake, real=ALICE, delegate=signer)
    fake.seed("System", "Account", [ALICE], {"data": {"free": 0, "frozen": 0}})

    result = _btcli(*_TRANSFER, "--proxy-for", ALICE, "--mev-shield", "--proxied-carrier")
    assert result.exit_code == 2, result.output
    assert f"free TAO of {ALICE}" in result.output
    assert f"fund {ALICE} with free TAO" in result.output
    assert "the signing account" not in result.output
    assert fake.submissions == []


@pytest.mark.parametrize("method", ["execute", "submit_shielded"])
async def test_sdk_multisig_refuses_proxied_carrier(client, substrate, method):
    from bittensor.intents.multisig import MultisigExecute, MultisigThreshold1

    intents = [
        MultisigThreshold1(other_signatories=[ALICE], call={"op": "remark", "remark": "0x01"}),
        MultisigExecute(
            threshold=2, other_signatories=[ALICE], call={"op": "remark", "remark": "0x01"}
        ),
    ]
    for intent in intents:
        with pytest.raises(ValueError, match="proxied_carrier cannot apply to a multisig"):
            await getattr(client, method)(
                intent,
                dev_wallet(),
                proxy_for=BOB,
                proxied_carrier=True,
                **({"shielded": True} if method == "execute" else {}),
            )
    assert substrate.submissions == []


def test_cli_explicit_multisig_op_refuses_proxied_carrier(fake, wallet_dir):
    import typer

    from bittensor.cli.context import AppContext
    from bittensor.cli.output import Output
    from bittensor.intents.multisig import MultisigExecute

    _shield_ready(fake)
    errors: list[tuple[str, str | None]] = []
    ctx = AppContext(
        network="local",
        wallet_name=test_cli._WALLET_NAME,
        hotkey_name="default",
        wallet_path=wallet_dir,
        dry_run=False,
        assume_yes=True,
        output=Output(json_mode=False),
        proxied_carrier=True,
    )
    ctx.output.error = lambda msg, help=None: errors.append((msg, help))
    intent = MultisigExecute(
        threshold=2, other_signatories=[ALICE], call={"op": "remark", "remark": "0x01"}
    )
    with pytest.raises(typer.Exit) as exc:
        ctx.submit(intent, proxy_for=ALICE)
    assert exc.value.exit_code == 2
    assert any("--proxied-carrier cannot apply to a multisig approval" in m for m, _ in errors)
    assert fake.submissions == []


async def test_shield_carrier_fee_payer_uses_consent_for_ordinary_accounts():
    """Consent + zero-delay proxy sponsors when AccountPolicy is unrestricted."""
    substrate = FakeSubstrate()
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == ALICE
    substrate.seed("Proxy", "RealPaysFeeConsentV1", [BOB, ALICE], ())
    # Consent alone is not enough: runtime also requires a zero-delay grant.
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == ALICE
    seed_zero_delay_proxy(substrate, real=BOB, delegate=ALICE)
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == BOB


async def test_shield_carrier_fee_payer_requires_account_policy_for_pq_real():
    """After PQ upgrade, consent for an ineligible classical delegate does not sponsor.

    Matches ``is_real_pays_fee``: RealPaysFeeConsentV1 AND AccountPolicy::contains.
    """
    substrate = FakeSubstrate()
    substrate.seed("Proxy", "RealPaysFeeConsentV1", [BOB, ALICE], ())
    seed_zero_delay_proxy(substrate, real=BOB, delegate=ALICE)
    # PQ-required real (ML-DSA); classical ALICE fails AccountPolicy.
    substrate.seed(
        "HashedAccounts", "MlDsaAccounts", [BOB], {"descriptor": b"\x02\x05" + b"\x00" * 64}
    )
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == ALICE
    # Eligible PQ delegate restores real-pays-fee.
    substrate.seed(
        "HashedAccounts", "MlDsaAccounts", [ALICE], {"descriptor": b"\x02\x05" + b"\x01" * 64}
    )
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == BOB


async def test_shield_carrier_fee_payer_honors_mldsa65_commitment_as_pq():
    """A nonzero MlDsa65 ``PqCommitmentOf`` is non-ECC PQ (``is_non_ecc_pq_bound``).

    That raises the real's floor to PqRequired and lets a delegate with the same
    commitment class meet the floor — P384Rolling alone must not.
    """
    substrate = FakeSubstrate()
    substrate.seed("Proxy", "RealPaysFeeConsentV1", [BOB, ALICE], ())
    seed_zero_delay_proxy(substrate, real=BOB, delegate=ALICE)
    mldsa = {"alg": "MlDsa65", "hash": "0x" + "ab" * 32}
    p384 = {"alg": "P384Rolling", "hash": "0x" + "cd" * 32}
    # Rolling ECC commitment only → Committed floor; classical ALICE fails.
    substrate.seed("PqKeys", "PqCommitmentOf", [BOB], p384)
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == ALICE
    # P384Rolling on the delegate meets Committed.
    substrate.seed("PqKeys", "PqCommitmentOf", [ALICE], p384)
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == BOB

    # Nonzero MlDsa65 on the real upgrades to PqRequired; P384 delegate no longer qualifies.
    substrate.seed("PqKeys", "PqCommitmentOf", [BOB], mldsa)
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == ALICE
    # MlDsa65 commitment on the delegate satisfies PqRequired.
    substrate.seed("PqKeys", "PqCommitmentOf", [ALICE], mldsa)
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == BOB


async def test_shield_carrier_fee_payer_propagates_policy_read_failures():
    """Failed PQ/policy reads must not be treated as absent (unrestricted) storage."""
    substrate = FakeSubstrate()
    substrate.seed("Proxy", "RealPaysFeeConsentV1", [BOB, ALICE], ())
    seed_zero_delay_proxy(substrate, real=BOB, delegate=ALICE)
    original_exists = substrate.storage_exists

    async def exists(module, storage, params=None, block_hash=None):
        if module == "HashedAccounts" and storage == "MlDsaAccounts":
            raise RuntimeError("rpc unavailable")
        return await original_exists(module, storage, params, block_hash=block_hash)

    substrate.storage_exists = exists
    with pytest.raises(RuntimeError, match="rpc unavailable"):
        await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE)


async def test_shield_carrier_fee_payer_pins_all_reads_to_one_block():
    """Consent, AccountPolicy, and Proxies lookups must share one block hash."""
    substrate = FakeSubstrate()
    substrate.seed("Proxy", "RealPaysFeeConsentV1", [BOB, ALICE], ())
    seed_zero_delay_proxy(substrate, real=BOB, delegate=ALICE)
    pin = "0x" + "ab" * 32
    seen: list[str | None] = []
    original_exists = substrate.storage_exists
    original_query = substrate.query

    async def exists(module, storage, params=None, block_hash=None):
        seen.append(block_hash)
        return await original_exists(module, storage, params, block_hash=block_hash)

    async def query(module, storage, params=None, block_hash=None):
        seen.append(block_hash)
        return await original_query(module, storage, params, block_hash=block_hash)

    substrate.storage_exists = exists
    substrate.query = query
    assert (
        await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE, block_hash=pin) == BOB
    )
    assert seen
    assert all(hash_ == pin for hash_ in seen)


async def test_shield_carrier_fee_payer_requires_zero_delay_proxy():
    """Delayed proxy grants never redirect the carrier fee (runtime delay gate)."""
    substrate = FakeSubstrate()
    substrate.seed("Proxy", "RealPaysFeeConsentV1", [BOB, ALICE], ())
    seed_zero_delay_proxy(substrate, real=BOB, delegate=ALICE, delay=1)
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == ALICE


async def test_shield_carrier_fee_payer_rejects_weights_proxy_type():
    """Weights/Validate never receive the universal submit_encrypted grant."""
    substrate = FakeSubstrate()
    substrate.seed("Proxy", "RealPaysFeeConsentV1", [BOB, ALICE], ())
    seed_zero_delay_proxy(substrate, real=BOB, delegate=ALICE, proxy_type="Weights")
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == ALICE
    seed_zero_delay_proxy(substrate, real=BOB, delegate=ALICE, proxy_type="NonTransfer")
    assert await shield_carrier_fee_payer(substrate, real=BOB, delegate=ALICE) == BOB
