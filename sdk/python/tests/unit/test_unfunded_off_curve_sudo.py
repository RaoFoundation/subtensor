"""Unit tests for unfunded off-curve rotating Sudo signing & PQ consensus error descriptions."""

from __future__ import annotations

import asyncio

from bittensor._transport.interface import SubstrateConnection
from bittensor.error_descriptions.pq_consensus import DESCRIPTIONS as PQ_CONSENSUS_DESCRIPTIONS
from bittensor.sp_core import CRYPTO_HASHED, HASHED_CRYPTO_TYPES, Keypair, is_off_curve


def _find_off_curve_rotating_keypair(crypto_type: int) -> Keypair:
    for i in range(1, 256):
        kp = Keypair.create_from_seed(bytes([i]) * 32, crypto_type=crypto_type)
        if is_off_curve(kp):
            return kp
    raise AssertionError(f"failed to find off-curve keypair for crypto_type={crypto_type}")


class _FakeCodec:
    def constant(self, pallet: str, name: str):
        if pallet == "HashedAccounts" and name in (
            "RegistrationDeposit",
            "MlDsaRegistrationDeposit",
        ):
            return 10_000
        if pallet == "HashedAccounts" and name == "FalconAccountProfiles":
            return [6, 7, 8, 9]
        return None


class _FakeRuntimes:
    async def codec_at(self, _block_hash: str):
        return _FakeCodec()


class _FakeTransport(SubstrateConnection):
    def __init__(self, *, sudo_ss58: str, enabled: bool, free_balance: int):
        self._runtimes = _FakeRuntimes()
        self._sudo_ss58 = sudo_ss58
        self._enabled = enabled
        self._free_balance = free_balance

    async def query(self, module: str, storage_function: str, params=None, block_hash=None):
        if module == "AdminUtils" and storage_function == "HashedAccountsEnabled":
            return self._enabled
        if module == "Sudo" and storage_function == "Key":
            return self._sudo_ss58
        if module == "HashedAccounts" and storage_function in ("Accounts", "MlDsaAccounts"):
            return None
        if module == "System" and storage_function == "Account":
            return {"nonce": 0, "data": {"free": self._free_balance}}
        raise AssertionError(f"unexpected query {module}.{storage_function}")


def test_unfunded_off_curve_rotating_sudo_auto_registers_whether_enabled_or_disabled():
    for crypto_type in HASHED_CRYPTO_TYPES:
        kp = _find_off_curve_rotating_keypair(crypto_type)
        for enabled in (False, True):
            transport = _FakeTransport(
                sudo_ss58=kp.ss58_address,
                enabled=enabled,
                free_balance=0,
            )
            snapshot = asyncio.run(transport._hashed_snapshot_at(kp, block_hash="0x" + "11" * 32))
            assert snapshot.address == kp.ss58_address
            assert snapshot.generation == 0
            assert snapshot.nonce == 0


def test_unfunded_non_sudo_off_curve_rotating_account_still_rejected():
    kp = _find_off_curve_rotating_keypair(CRYPTO_HASHED)
    transport = _FakeTransport(
        sudo_ss58="5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY",
        enabled=True,
        free_balance=0,
    )
    try:
        asyncio.run(transport._hashed_snapshot_at(kp, block_hash="0x" + "22" * 32))
    except Exception as exc:
        assert "not registered" in str(exc)
    else:
        raise AssertionError("unfunded non-Sudo rotating account should be rejected")


def test_pq_consensus_error_descriptions_match_current_pallet():
    invalid_desc = PQ_CONSENSUS_DESCRIPTIONS["InvalidDescriptor"]
    assert "RegistrationDescriptor" in invalid_desc
    assert "version == 1" not in invalid_desc
    dup_desc = PQ_CONSENSUS_DESCRIPTIONS["DuplicateEquivocationReport"]
    assert "(set_id, authority_id)" in dup_desc
    assert "(set_id, round, authority_id)" not in dup_desc
