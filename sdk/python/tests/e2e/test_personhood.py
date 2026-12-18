"""Live localnet E2E coverage for pallet-personhood, IPersonhood precompile, and SDK flows."""

from __future__ import annotations

import asyncio
import os
from types import SimpleNamespace

import pytest
from eth_account import Account
from eth_utils import to_checksum_address

import bittensor as bt
from bittensor.evm import addresses as evm_addresses
from bittensor.evm import precompiles as evm_precompiles
from bittensor.evm import rpc as evm_rpc
from bittensor.intents import (
    AddProxy,
    AttestPersonhood,
    Batch,
    BurnedRegister,
    FundEvmKey,
    RegisterSubnet,
    RevokePersonhood,
    Transfer,
    UnlinkPersonhood,
)
from bittensor.sp_core import Keypair
from tests.harness.samples import dev_wallet

E2E_ENDPOINT = os.getenv("E2E_ENDPOINT")

pytestmark = [
    pytest.mark.asyncio,
    pytest.mark.skipif(not E2E_ENDPOINT, reason="requires E2E_ENDPOINT with a writable localnet"),
]

# Initcode deploying a 33-byte contract forwarding calldata via CALL to Dispatch (0x06).
_DISPATCH_FORWARDER_INITCODE = bytes(
    [
        0x60,
        0x21,
        0x60,
        0x0C,
        0x60,
        0x00,
        0x39,
        0x60,
        0x21,
        0x60,
        0x00,
        0xF3,
        0x36,
        0x60,
        0x00,
        0x60,
        0x00,
        0x37,
        0x60,
        0x00,
        0x60,
        0x00,
        0x36,
        0x60,
        0x00,
        0x60,
        0x00,
        0x60,
        0x06,
        0x5A,
        0xF1,
        0x60,
        0x1B,
        0x57,
        0x60,
        0x00,
        0x60,
        0x00,
        0xFD,
        0x5B,
        0x60,
        0x00,
        0x60,
        0x00,
        0xF3,
    ]
)


def _seeded_wallet(seed_byte: int) -> SimpleNamespace:
    ck = Keypair.create_from_seed(bytes([seed_byte]) * 32)
    hk = Keypair.create_from_seed(bytes([seed_byte ^ 0x80]) * 32)
    return SimpleNamespace(
        coldkey=ck,
        coldkeypub=Keypair(ss58_address=ck.ss58_address),
        hotkey=hk,
    )


async def test_personhood_lifecycle_batch_proxy_and_evm_end_to_end() -> None:
    alice = dev_wallet("//Alice", "//Alice//hot")
    bob = dev_wallet("//Bob", "//Bob//hot")
    unfunded = _seeded_wallet(0x61)
    proxy_any = _seeded_wallet(0x62)
    proxy_nt = _seeded_wallet(0x63)
    person_a = "0x" + "11" * 32
    person_b = "0x" + "22" * 32

    http_url = E2E_ENDPOINT.replace("ws://", "http://").replace("wss://", "https://")
    pc = evm_precompiles.get_precompile("personhood")
    fn = pc.function("getAttestation")
    rpc = evm_rpc.EvmRpc(http_url)

    def eth_call_attestation(attester_ss58: str, coldkey_ss58: str):
        data = evm_precompiles.encode_call(fn, [attester_ss58, coldkey_ss58])
        raw = rpc.call("eth_call", [{"to": pc.address, "data": data}, "latest"])
        return evm_precompiles.decode_result(fn, raw)

    async with bt.Client(E2E_ENDPOINT, fallback_endpoints=[], archive_endpoints=[]) as client:
        # 1. Insert, read, update with inclusive expiry, and unlink.
        res_attest = await client.execute(
            AttestPersonhood(coldkey_ss58=bob, person_id=person_a), alice
        )
        assert res_attest.success, res_attest.message
        att = await client.identity.attestation(alice, bob)
        assert att is not None and att.valid is True and att.person_id == person_a
        assert att.deposit.rao == int(
            await client.constant(bt.constants.Personhood.AttestationDeposit)
        )

        # Preflight warns on reversed-role mistake before signing.
        rev_plan = await client.plan(RevokePersonhood(coldkey_ss58=alice), bob)
        assert rev_plan.ok and any("unlink_personhood" in w for w in rev_plan.warnings)

        # In-place update with future expiry; verify inclusive expiry at block E and expired at E+1.
        expiry_block = (await client.block()) + 3
        res_upd = await client.execute(
            AttestPersonhood(coldkey_ss58=bob, person_id=person_b, expires_at=expiry_block), alice
        )
        assert res_upd.success, res_upd.message
        await client.wait_for_block(expiry_block + 1, timeout=60)
        at_e = await (await client.at(expiry_block)).identity.attestation(alice, bob)
        after_e = await (await client.at(expiry_block + 1)).identity.attestation(alice, bob)
        assert at_e is not None and at_e.valid is True
        assert after_e is not None and after_e.valid is False

        # Subject unlinks expired row; 0-TAO coldkey can still be attested.
        assert (await client.execute(UnlinkPersonhood(attester_ss58=alice), bob)).success
        assert await client.identity.attestation(alice, bob) is None
        assert (
            await client.execute(AttestPersonhood(coldkey_ss58=unfunded, person_id=person_a), alice)
        ).success

        # 2. Subnet batch reads (subnet_personhood, coldkey batch, attester scan).
        res_sn = await client.execute(RegisterSubnet(), alice)
        if res_sn.success:
            netuid = max(s.netuid for s in await client.subnets.all())
        else:
            non_root = [s.netuid for s in await client.subnets.all() if s.netuid > 0]
            assert non_root, res_sn.message
            netuid = max(non_root)
        alice_hk = _seeded_wallet(0x65).hotkey
        bob_hk = _seeded_wallet(0x66).hotkey
        for signer, hk in ((alice, alice_hk), (bob, bob_hk)):
            assert (
                await client.execute(
                    BurnedRegister(netuid=netuid, hotkey_ss58=hk.ss58_address), signer
                )
            ).success
        future_exp = (await client.block()) + 500
        assert (
            await client.execute(
                Batch(
                    intents=[
                        AttestPersonhood(
                            coldkey_ss58=alice.coldkey.ss58_address, person_id=person_a
                        ),
                        AttestPersonhood(
                            coldkey_ss58=bob.coldkey.ss58_address,
                            person_id=person_b,
                            expires_at=future_exp,
                        ),
                    ]
                ),
                alice,
            )
        ).success

        sn_rows = await client.identity.subnet_personhood(netuid, alice)
        by_ck = {r["coldkey"]: r for r in sn_rows}
        assert by_ck[alice.coldkey.ss58_address]["valid"] is True
        assert by_ck[bob.coldkey.ss58_address]["person_id"] == person_b
        batched = await client.identity.attestations_for_coldkeys(
            alice, [alice.coldkey.ss58_address, bob.coldkey.ss58_address]
        )
        assert batched[bob.coldkey.ss58_address] is not None
        listed = await client.identity.attester_attestations(alice)
        assert any(r["coldkey"] == bob.coldkey.ss58_address and r["valid"] for r in listed)

        # 3. Proxy boundaries: NonTransfer denied, Any allowed.
        for delegate in (proxy_any, proxy_nt):
            assert (
                await client.execute(
                    Transfer(dest_ss58=delegate.coldkey.ss58_address, amount_tao=1), alice
                )
            ).success
        assert (
            await client.execute(
                AddProxy(delegate_ss58=proxy_any.coldkey.ss58_address, proxy_type="Any"), alice
            )
        ).success
        assert (
            await client.execute(
                AddProxy(delegate_ss58=proxy_nt.coldkey.ss58_address, proxy_type="NonTransfer"),
                alice,
            )
        ).success
        r_nt = await client.execute(
            RevokePersonhood(coldkey_ss58=unfunded),
            proxy_nt,
            proxy_for=alice.coldkey.ss58_address,
            proxy_type="NonTransfer",
        )
        assert not r_nt.success
        r_any = await client.execute(
            RevokePersonhood(coldkey_ss58=unfunded),
            proxy_any,
            proxy_for=alice.coldkey.ss58_address,
            proxy_type="Any",
        )
        assert r_any.success, r_any.message

        # 4. EVM: IPersonhood view + deployed contract calling Dispatch (0x06).
        assert eth_call_attestation(alice.coldkey.ss58_address, bob.coldkey.ss58_address) == [
            True,
            person_b,
            future_exp,
        ]
        evm_acct = Account.from_key(bytes([0x64]) * 32)
        assert (
            await client.execute(FundEvmKey(evm_address=evm_acct.address, amount_tao=5), alice)
        ).success
        chain_id = rpc.chain_id()
        gas_price = rpc.gas_price()
        nonce = rpc.get_nonce(evm_acct.address)
        signed_deploy = evm_acct.sign_transaction(
            {
                "nonce": nonce,
                "gasPrice": gas_price,
                "gas": 500_000,
                "value": 0,
                "data": "0x" + _DISPATCH_FORWARDER_INITCODE.hex(),
                "chainId": chain_id,
            }
        )
        deploy_hash = rpc.call(
            "eth_sendRawTransaction", ["0x" + signed_deploy.raw_transaction.hex()]
        )
        receipt = None
        for _ in range(120):
            receipt = rpc.call("eth_getTransactionReceipt", [deploy_hash])
            if receipt is not None:
                break
            await asyncio.sleep(0.5)
        assert receipt is not None and int(receipt["status"], 16) == 1
        contract_addr = to_checksum_address(receipt["contractAddress"])
        contract_ss58 = evm_addresses.h160_to_ss58(contract_addr)
        assert (
            await client.execute(Transfer(dest_ss58=contract_ss58, amount_tao=1), alice)
        ).success

        composed = await client.compose(
            bt.calls.Personhood.attest(
                coldkey=unfunded.coldkey.ss58_address,
                person_id=bytes.fromhex(person_a[2:]),
                expires_at=None,
            )
        )
        signed_call = evm_acct.sign_transaction(
            {
                "to": contract_addr,
                "nonce": nonce + 1,
                "gasPrice": gas_price,
                "gas": 500_000,
                "value": 0,
                "data": "0x" + composed.data.hex(),
                "chainId": chain_id,
            }
        )
        call_hash = rpc.call("eth_sendRawTransaction", ["0x" + signed_call.raw_transaction.hex()])
        call_receipt = None
        for _ in range(120):
            call_receipt = rpc.call("eth_getTransactionReceipt", [call_hash])
            if call_receipt is not None:
                break
            await asyncio.sleep(0.5)
        assert call_receipt is not None and int(call_receipt["status"], 16) == 1
        assert eth_call_attestation(contract_ss58, unfunded.coldkey.ss58_address) == [
            True,
            person_a,
            0,
        ]
