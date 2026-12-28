"""Unit tests for unfunded off-curve rotating Sudo signing & ECDSA / shielded Sudo helpers."""

from __future__ import annotations

import asyncio

from bittensor._transport.interface import SubstrateConnection
from bittensor.sp_core import (
    CRYPTO_ECDSA,
    CRYPTO_HASHED,
    CRYPTO_MLDSA65,
    CRYPTO_MLDSA65_FIXED,
    ECDSA_SIGNATURE_LEN,
    HASHED_CRYPTO_TYPES,
    Keypair,
    is_off_curve,
)


def _find_off_curve_rotating_keypair(crypto_type: int) -> Keypair:
    for i in range(1, 256):
        kp = Keypair.create_from_seed(bytes([i]) * 32, crypto_type=crypto_type)
        if is_off_curve(kp):
            return kp
    raise AssertionError(f"failed to find off-curve keypair for crypto_type={crypto_type}")


def _find_on_curve_rotating_keypair(crypto_type: int) -> Keypair:
    for i in range(1, 256):
        kp = Keypair.create_from_seed(bytes([i]) * 32, crypto_type=crypto_type)
        if not is_off_curve(kp):
            return kp
    raise AssertionError(f"failed to find on-curve keypair for crypto_type={crypto_type}")


class _FakeCodec:
    def constant(self, pallet: str, name: str):
        if pallet == "HashedAccounts" and name in (
            "RegistrationDeposit",
            "MlDsaRegistrationDeposit",
        ):
            return 10_000
        if pallet == "HashedAccounts" and name == "FalconAccountProfiles":
            return [6, 7, 8, 9]
        if pallet == "HashedAccounts" and name == "MldsaAccountProfiles":
            return [4, 5]
        return None


class _FakeRuntimes:
    async def codec_at(self, _block_hash: str):
        return _FakeCodec()


class _FakeTransport(SubstrateConnection):
    def __init__(
        self,
        *,
        sudo_ss58: str,
        enabled: bool,
        free_balance: int,
        proxies: dict | None = None,
    ):
        self._runtimes = _FakeRuntimes()
        self._sudo_ss58 = sudo_ss58
        self._enabled = enabled
        self._free_balance = free_balance
        self._proxies = proxies or {}

    async def query(self, module: str, storage_function: str, params=None, block_hash=None):
        if module == "AdminUtils" and storage_function == "HashedAccountsEnabled":
            return self._enabled
        if module == "PqKeys" and storage_function == "EcFrozen":
            return False
        if module == "Sudo" and storage_function == "Key":
            return self._sudo_ss58
        if module == "Proxy" and storage_function == "Proxies":
            real = (params or [""])[0]
            return (self._proxies.get(real, []), 0)
        if module == "HashedAccounts" and storage_function in ("Accounts", "MlDsaAccounts"):
            return None
        if module == "PqKeys" and storage_function == "PqCommitmentOf":
            return None
        if module == "System" and storage_function == "Account":
            return {"nonce": 0, "data": {"free": self._free_balance}}
        raise AssertionError(f"unexpected query {module}.{storage_function}")

    async def storage_exists(
        self, module: str, storage_function: str, params=None, block_hash=None
    ):
        return False


_DIRECT_SUDO_CALL = {
    "call_module": "Sudo",
    "call_function": "sudo",
    "call_args": [
        {
            "name": "call",
            "value": {
                "call_module": "System",
                "call_function": "remark",
                "call_args": [{"name": "remark", "value": "0x01"}],
            },
        }
    ],
}

_NON_SUDO_TRANSFER_CALL = {
    "call_module": "Balances",
    "call_function": "transfer_keep_alive",
    "call_args": [
        {"name": "dest", "value": "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"},
        {"name": "value", "value": 1},
    ],
}


def test_unfunded_off_curve_rotating_sudo_auto_registers_whether_enabled_or_disabled():
    for crypto_type in HASHED_CRYPTO_TYPES:
        kp = _find_off_curve_rotating_keypair(crypto_type)
        for enabled in (False, True):
            transport = _FakeTransport(
                sudo_ss58=kp.ss58_address,
                enabled=enabled,
                free_balance=0,
            )
            snapshot = asyncio.run(
                transport._hashed_snapshot_at(
                    kp, block_hash="0x" + "11" * 32, call=_DIRECT_SUDO_CALL
                )
            )
            assert snapshot.address == kp.ss58_address
            assert snapshot.generation == 0
            assert snapshot.nonce == 0
            # Finding #15: Sudo::Key sending a non-Sudo call must NOT get Sudo bypass.
            try:
                asyncio.run(
                    transport._hashed_snapshot_at(
                        kp, block_hash="0x" + "11" * 32, call=_NON_SUDO_TRANSFER_CALL
                    )
                )
            except Exception:
                pass
            else:
                raise AssertionError("non-Sudo call from Sudo::Key must not receive Sudo bypass")


def test_unfunded_non_sudo_off_curve_rotating_account_still_rejected():
    kp = _find_off_curve_rotating_keypair(CRYPTO_HASHED)
    transport = _FakeTransport(
        sudo_ss58="5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY",
        enabled=True,
        free_balance=0,
    )
    try:
        asyncio.run(
            transport._hashed_snapshot_at(kp, block_hash="0x" + "22" * 32, call=_DIRECT_SUDO_CALL)
        )
    except Exception as exc:
        assert "not registered" in str(exc)
    else:
        raise AssertionError("unfunded non-Sudo rotating account should be rejected")


def test_unfunded_on_curve_rotating_sudo_auto_registers_whether_enabled_or_disabled():
    for crypto_type in HASHED_CRYPTO_TYPES:
        kp = _find_on_curve_rotating_keypair(crypto_type)
        for enabled in (False, True):
            transport = _FakeTransport(
                sudo_ss58=kp.ss58_address,
                enabled=enabled,
                free_balance=0,
            )
            snapshot = asyncio.run(
                transport._hashed_snapshot_at(
                    kp, block_hash="0x" + "11" * 32, call=_DIRECT_SUDO_CALL
                )
            )
            assert snapshot.address == kp.ss58_address
            assert snapshot.generation == 0


def test_proxy_and_multisig_sudo_delegates_pass_when_disabled():
    delegate = _find_off_curve_rotating_keypair(CRYPTO_HASHED)
    sudo_proxy_call = {
        "call_module": "Proxy",
        "call_function": "proxy",
        "call_args": [
            {"name": "real", "value": "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"},
            {"name": "force_proxy_type", "value": None},
            {
                "name": "call",
                "value": {
                    "call_module": "Sudo",
                    "call_function": "sudo",
                    "call_args": [
                        {
                            "name": "call",
                            "value": {
                                "call_module": "System",
                                "call_function": "remark",
                                "call_args": [{"name": "remark", "value": "0x01"}],
                            },
                        }
                    ],
                },
            },
        ],
    }
    allowed_transport = _FakeTransport(
        sudo_ss58="5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY",
        enabled=False,
        free_balance=0,
        proxies={
            "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY": [
                {"delegate": delegate.ss58_address, "proxy_type": "Any", "delay": 0}
            ]
        },
    )
    snap = asyncio.run(
        allowed_transport._hashed_snapshot_at(
            delegate, block_hash="0x" + "33" * 32, call=sudo_proxy_call
        )
    )
    assert snap.generation == 0

    # Restricted NonTransfer proxy MUST NOT unlock Sudo override when HashedAccountsEnabled=False.
    denied_transport = _FakeTransport(
        sudo_ss58="5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY",
        enabled=False,
        free_balance=0,
        proxies={
            "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY": [
                {"delegate": delegate.ss58_address, "proxy_type": "NonTransfer", "delay": 0}
            ]
        },
    )
    try:
        asyncio.run(
            denied_transport._hashed_snapshot_at(
                delegate, block_hash="0x" + "33" * 32, call=sudo_proxy_call
            )
        )
    except Exception as exc:
        assert "not enabled" in str(exc)
    else:
        raise AssertionError("NonTransfer proxy delegate must not unlock Sudo override")


def test_ecdsa_payment_info_uses_65_byte_dummy_signature():
    from types import SimpleNamespace

    alice = Keypair.create_from_uri("//Alice")
    ec_kp = SimpleNamespace(
        crypto_type=CRYPTO_ECDSA,
        ss58_address=alice.ss58_address,
        public_key=bytes(alice.public_key),
    )
    seen_signatures: list[bytes] = []

    class _PaymentMockTransport(SubstrateConnection):
        class _Nonces:
            async def next_for(self, _addr: str, *, use_cache: bool = True):
                return 0

        class _Sessions:
            async def request(self, _method: str, _params):
                return "0x" + "00" * 32

        def __init__(self):
            self._runtimes = _FakeRuntimes()
            self._nonces = self._Nonces()
            self._session = self._Sessions()

        async def sign_without_nonce_tracking(
            self, call, keypair, *, nonce, era=None, signature=None, **_kw
        ):
            seen_signatures.append(bytes(signature))

            class _Ext:
                data = b"\x01\x02\x03"

            return _Ext()

        async def compose_call(self, module, function, params):
            return {"call_module": module, "call_function": function}

    import bittensor._transport.interface as iface_mod

    orig_decode = iface_mod.decode_runtime_api_result
    iface_mod.decode_runtime_api_result = lambda *_a, **_kw: {"partial_fee": 123}
    try:
        t = _PaymentMockTransport()
        asyncio.run(t.get_payment_info({"call_module": "System"}, ec_kp))
        asyncio.run(t.get_shielded_payment_info({"call_module": "System"}, ec_kp, period=8))
    finally:
        iface_mod.decode_runtime_api_result = orig_decode
    assert len(seen_signatures) == 3
    assert all(len(sig) == ECDSA_SIGNATURE_LEN for sig in seen_signatures)


def _make_sudo_remark_call() -> dict:
    return {
        "call_module": "Sudo",
        "call_function": "sudo",
        "call_args": [
            {
                "name": "call",
                "value": {
                    "call_module": "System",
                    "call_function": "remark",
                    "call_args": [{"name": "remark", "value": "0x01"}],
                },
            }
        ],
    }


def _make_proxy_sudo_call(real_ss58: str) -> dict:
    return {
        "call_module": "Proxy",
        "call_function": "proxy",
        "call_args": [
            {"name": "real", "value": real_ss58},
            {"name": "force_proxy_type", "value": None},
            {"name": "call", "value": _make_sudo_remark_call()},
        ],
    }


def test_prepare_hashed_snapshot_forwards_call_for_disabled_and_on_curve_sudo_delegates():
    sudo_owner = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
    on_curve_delegate = _find_on_curve_rotating_keypair(CRYPTO_HASHED)
    sudo_proxy_call = _make_proxy_sudo_call(sudo_owner)

    class _SnapshotTransport(_FakeTransport):
        class _Nonces:
            async def next_for(self, _addr: str, *, use_cache: bool = True):
                return 0

        def __init__(self, **kw):
            super().__init__(**kw)
            self._nonces = self._Nonces()

        async def get_chain_finalised_head(self):
            return "0x" + "44" * 32

    transport = _SnapshotTransport(
        sudo_ss58=sudo_owner,
        enabled=False,
        free_balance=0,
        proxies={
            sudo_owner: [
                {"delegate": on_curve_delegate.ss58_address, "proxy_type": "Any", "delay": 0}
            ]
        },
    )
    snap = asyncio.run(transport.prepare_hashed_snapshot(on_curve_delegate, call=sudo_proxy_call))
    assert snap.address == on_curve_delegate.ss58_address
    assert snap.generation == 0

    # Without call=, disabled-chain / unregistered on-curve delegate MUST still fail.
    try:
        asyncio.run(transport.prepare_hashed_snapshot(on_curve_delegate))
    except Exception as exc:
        assert "not enabled" in str(exc)
    else:
        raise AssertionError("prepare_hashed_snapshot without call= must reject disabled non-sudo")


def test_mev_shield_submit_encrypted_sudo_recognition_rules():
    sudo_owner = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
    any_del = _find_off_curve_rotating_keypair(CRYPTO_MLDSA65)
    restricted_del = Keypair.create_from_seed(bytes([91]) * 32, CRYPTO_MLDSA65_FIXED)
    delayed_del = Keypair.create_from_seed(bytes([92]) * 32, CRYPTO_MLDSA65_FIXED)
    outsider = Keypair.create_from_seed(bytes([93]) * 32, CRYPTO_MLDSA65_FIXED)
    shield_call = {
        "call_module": "MevShield",
        "call_function": "submit_encrypted",
        "call_args": [{"name": "ciphertext", "value": "0x" + "ab" * 64}],
    }
    transport = _FakeTransport(
        sudo_ss58=sudo_owner,
        enabled=False,
        free_balance=0,
        proxies={
            sudo_owner: [
                {"delegate": any_del.ss58_address, "proxy_type": "Any", "delay": 0},
                {
                    "delegate": restricted_del.ss58_address,
                    "proxy_type": "SudoUncheckedSetCode",
                    "delay": 0,
                },
                {"delegate": delayed_del.ss58_address, "proxy_type": "Any", "delay": 5},
            ]
        },
    )
    block = "0x" + "55" * 32
    assert asyncio.run(transport._is_sudo_key_at(sudo_owner, block, call=shield_call)) is True
    assert (
        asyncio.run(transport._is_sudo_key_at(any_del.ss58_address, block, call=shield_call))
        is True
    )
    assert (
        asyncio.run(transport._is_sudo_key_at(restricted_del.ss58_address, block, call=shield_call))
        is False
    )
    assert (
        asyncio.run(transport._is_sudo_key_at(delayed_del.ss58_address, block, call=shield_call))
        is False
    )
    assert (
        asyncio.run(transport._is_sudo_key_at(outsider.ss58_address, block, call=shield_call))
        is False
    )


def test_get_shielded_payment_info_passes_call_for_disabled_fixed_pq_sudo_proxy():
    import bittensor._transport.interface as iface_mod

    sudo_owner = "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"
    any_delegate = Keypair.create_from_seed(bytes([71]) * 32, CRYPTO_MLDSA65_FIXED)
    restricted_delegate = Keypair.create_from_seed(bytes([72]) * 32, CRYPTO_MLDSA65_FIXED)
    sudo_proxy_call = _make_proxy_sudo_call(sudo_owner)

    class _ShieldFeeTransport(_FakeTransport):
        class _Nonces:
            async def next_for(self, _addr: str, *, use_cache: bool = True):
                return 0

        class _Sessions:
            async def request(self, _method: str, _params):
                return "0x" + "00" * 32

        def __init__(self, **kw):
            super().__init__(**kw)
            self._nonces = self._Nonces()
            self._session = self._Sessions()

        async def get_chain_finalised_head(self):
            return "0x" + "66" * 32

        async def genesis_hash(self):
            return "0x" + "00" * 32

        async def _normalize_era_at(self, era, _block_hash, _codec):
            return era, "0x" + "00" * 32

        async def compose_call(self, module, function, params, **_kw):
            return {
                "call_module": module,
                "call_function": function,
                "call_args": [{"name": k, "value": v} for k, v in params.items()],
            }

    async def _fake_sign_and_assemble(*_args, **_kw):
        class _Ext:
            data = b"\x01" * 128

        return _Ext()

    transport = _ShieldFeeTransport(
        sudo_ss58=sudo_owner,
        enabled=False,
        free_balance=0,
        proxies={
            sudo_owner: [
                {"delegate": any_delegate.ss58_address, "proxy_type": "Any", "delay": 0},
                {
                    "delegate": restricted_delegate.ss58_address,
                    "proxy_type": "SudoUncheckedSetCode",
                    "delay": 0,
                },
            ]
        },
    )
    orig_assemble = iface_mod._sign_and_assemble
    orig_decode = iface_mod.decode_runtime_api_result
    iface_mod._sign_and_assemble = _fake_sign_and_assemble
    iface_mod.decode_runtime_api_result = lambda *_a, **_kw: {"partial_fee": 456}
    try:
        info = asyncio.run(
            transport.get_shielded_payment_info(sudo_proxy_call, any_delegate, period=8)
        )
        assert info == {"partial_fee": 456}

        # Restricted SudoUncheckedSetCode proxy MUST be rejected on disabled chain.
        try:
            asyncio.run(
                transport.get_shielded_payment_info(sudo_proxy_call, restricted_delegate, period=8)
            )
        except Exception as exc:
            assert "disabled" in str(exc)
        else:
            raise AssertionError("restricted proxy must not pass disabled shielded payment info")
    finally:
        iface_mod._sign_and_assemble = orig_assemble
        iface_mod.decode_runtime_api_result = orig_decode


def test_create_multisig_extrinsic_auto_max_weight_works_for_disabled_and_on_curve_sudo():
    import bittensor._transport.interface as iface_mod

    on_curve_rot = _find_on_curve_rotating_keypair(CRYPTO_MLDSA65)
    fixed_pq = Keypair.create_from_seed(bytes([81]) * 32, CRYPTO_MLDSA65_FIXED)
    other = Keypair.create_from_seed(bytes([82]) * 32, CRYPTO_MLDSA65_FIXED)
    inner_sudo = _make_sudo_remark_call()

    class _MultisigCodec(_FakeCodec):
        def call_hash(self, _call):
            return b"\x11" * 32

        def compose_call(self, module, function, params):
            return {
                "call_module": module,
                "call_function": function,
                "call_args": [{"name": k, "value": v} for k, v in params.items()],
            }

    class _MultisigRuntimes:
        async def codec_at(self, _block_hash):
            return _MultisigCodec()

    class _MultisigTransport(_FakeTransport):
        ss58_format = 42

        class _Nonces:
            async def next_for(self, _addr: str, *, use_cache: bool = True):
                return 0

        class _Sessions:
            async def request(self, _method: str, _params):
                return "0x" + "00" * 32

        def __init__(self, *, pending_multisig=None, **kw):
            super().__init__(**kw)
            self._runtimes = _MultisigRuntimes()
            self._nonces = self._Nonces()
            self._session = self._Sessions()
            self._pending_multisig = pending_multisig
            self.signed_calls: list[dict] = []

        async def get_chain_finalised_head(self):
            return "0x" + "77" * 32

        async def get_chain_head(self):
            return "0x" + "77" * 32

        async def genesis_hash(self):
            return "0x" + "00" * 32

        async def _normalize_era(self, era):
            return era or "00", "0x" + "00" * 32

        async def _normalize_era_at(self, era, _block_hash, _codec):
            return era or "00", "0x" + "00" * 32

        async def query(self, module: str, storage_function: str, params=None, block_hash=None):
            if module == "Multisig" and storage_function == "Multisigs":
                return self._pending_multisig
            return await super().query(module, storage_function, params, block_hash)

        async def create_signed_extrinsic(self, call, keypair, **_kw):
            self.signed_calls.append(call)
            return call

    async def _fake_sign_and_assemble(*_args, **_kw):
        class _Ext:
            data = b"\x02" * 64

        return _Ext()

    orig_assemble = iface_mod._sign_and_assemble
    orig_decode = iface_mod.decode_runtime_api_result
    iface_mod._sign_and_assemble = _fake_sign_and_assemble
    iface_mod.decode_runtime_api_result = lambda *_a, **_kw: {
        "weight": {"ref_time": 999, "proof_size": 77}
    }
    try:
        # 1. Opening a 2-of-2 Sudo multisig (`Multisig.Multisigs == None`) yields
        #    `DisabledPauseOnly`: off-curve `fixed_pq` succeeds while paused, whereas an
        #    unregistered on-curve rotating signatory (`on_curve_rot`) MUST fail!
        ms_rot = iface_mod._multisig_account(
            [on_curve_rot.ss58_address, other.ss58_address], 2, 42, account_mode="safe"
        )
        opening_rot_transport = _MultisigTransport(
            sudo_ss58=ms_rot.ss58_address,
            enabled=False,
            free_balance=0,
            pending_multisig=None,
        )
        try:
            asyncio.run(
                opening_rot_transport.create_multisig_extrinsic(
                    inner_sudo, on_curve_rot, ms_rot, max_weight=None
                )
            )
        except Exception as exc:
            assert "not enabled" in str(exc) or "registered" in str(exc)
        else:
            raise AssertionError(
                "opening 2-of-2 Sudo multisig must NOT grant Full unregistered on-curve bypass"
            )

        # 2. Finalizing a 2-of-2 Sudo multisig (`other` already approved -> threshold met)
        #    grants `Full` for `on_curve_rot`; opening still grants `DisabledPauseOnly` for
        #    off-curve `fixed_pq`.
        pending_from_other = {
            "when": {"height": 5, "index": 1},
            "deposit": 100,
            "depositor": other.ss58_address,
            "approvals": [other.ss58_address],
        }
        for kp, pending in ((on_curve_rot, pending_from_other), (fixed_pq, None)):
            ms = iface_mod._multisig_account(
                [kp.ss58_address, other.ss58_address], 2, 42, account_mode="safe"
            )
            transport = _MultisigTransport(
                sudo_ss58=ms.ss58_address,
                enabled=False,
                free_balance=0,
                pending_multisig=pending,
            )
            composed = asyncio.run(
                transport.create_multisig_extrinsic(inner_sudo, kp, ms, max_weight=None)
            )
            assert composed["call_module"] == "Multisig"
            assert composed["call_function"] == "as_multi_safe"
            args = {a["name"]: a["value"] for a in composed["call_args"]}
            assert args["max_weight"] == {"ref_time": 999, "proof_size": 77}

            # Non-Sudo multisig MUST still fail on disabled chain.
            non_sudo_transport = _MultisigTransport(
                sudo_ss58="5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY",
                enabled=False,
                free_balance=0,
                pending_multisig=pending,
            )
            try:
                asyncio.run(
                    non_sudo_transport.create_multisig_extrinsic(
                        inner_sudo, kp, ms, max_weight=None
                    )
                )
            except Exception as exc:
                assert "disabled" in str(exc) or "not enabled" in str(exc)
            else:
                raise AssertionError(
                    "non-Sudo multisig must fail automatic max_weight when disabled"
                )
    finally:
        iface_mod._sign_and_assemble = orig_assemble
        iface_mod.decode_runtime_api_result = orig_decode


def test_executor_submit_encrypted_call_passes_call_to_prepare_hashed_snapshot():
    from types import SimpleNamespace

    import bittensor.executor as executor_mod
    from bittensor.executor import Executor

    kp = _find_on_curve_rotating_keypair(CRYPTO_HASHED)
    sudo_proxy_call = _make_proxy_sudo_call("5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY")
    seen_calls: list[object] = []

    class _FakeSub:
        async def mev_next_key(self):
            return b"\x00" * 1184, 13

        async def block_number(self):
            return 10

        async def block_hash(self, _number=None):
            return "0x" + "11" * 32

        async def prepare_hashed_snapshot(self, keypair, *, reserve_nonces=False, call=None):
            seen_calls.append(call)
            return SimpleNamespace(nonce=0)

        async def sign_extrinsic(self, call, keypair, **_kw):
            return b"\x01\x02\x03", "0x" + "aa" * 32

        async def compose(self, call):
            return call

        async def submit(self, outer, keypair, **_kw):
            from bittensor.result import ExtrinsicResult

            return ExtrinsicResult(success=False)

    orig_enc = executor_mod._core.encrypt_mlkem768
    executor_mod._core.encrypt_mlkem768 = lambda _pk, _pt, include_key_hash=True: b"\x00" * 64
    try:
        ex = Executor(_FakeSub())
        asyncio.run(
            ex._submit_encrypted_call(
                sudo_proxy_call,
                kp,
                {},
                period=8,
                wait_for_inclusion=False,
                wait_for_finalization=False,
            )
        )
    finally:
        executor_mod._core.encrypt_mlkem768 = orig_enc

    assert seen_calls == [sudo_proxy_call]


def test_nested_multisig_sudo_opening_is_allowed_while_hashed_accounts_paused():
    import bittensor._transport.interface as iface_mod

    m1 = Keypair.create_from_seed(bytes([0xA1]) * 32, crypto_type=CRYPTO_MLDSA65)
    m2 = Keypair.create_from_seed(bytes([0xA2]) * 32, crypto_type=CRYPTO_MLDSA65)
    m3 = Keypair.create_from_seed(bytes([0xA3]) * 32, crypto_type=CRYPTO_MLDSA65)
    inner_ms = iface_mod._multisig_account(
        [m1.ss58_address, m2.ss58_address], 2, 42, account_mode="legacy"
    )
    outer_ms = iface_mod._multisig_account(
        [inner_ms.ss58_address, m3.ss58_address], 2, 42, account_mode="legacy"
    )

    outer_open_call = {
        "call_module": "Multisig",
        "call_function": "as_multi",
        "call_hash": "0x" + "11" * 32,
        "call_args": [
            {"name": "threshold", "value": 2},
            {"name": "other_signatories", "value": [m3.ss58_address]},
            {"name": "maybe_timepoint", "value": None},
            {"name": "call", "value": {**_DIRECT_SUDO_CALL, "call_hash": "0x" + "22" * 32}},
            {"name": "max_weight", "value": {"ref_time": 100, "proof_size": 10}},
        ],
    }
    nested_open_call = {
        "call_module": "Multisig",
        "call_function": "as_multi",
        "call_args": [
            {"name": "threshold", "value": 2},
            {"name": "other_signatories", "value": [m2.ss58_address]},
            {"name": "maybe_timepoint", "value": None},
            {"name": "call", "value": outer_open_call},
            {"name": "max_weight", "value": {"ref_time": 200, "proof_size": 20}},
        ],
    }
    nested_finalize_inner_call = {
        "call_module": "Multisig",
        "call_function": "as_multi",
        "call_args": [
            {"name": "threshold", "value": 2},
            {"name": "other_signatories", "value": [m1.ss58_address]},
            {"name": "maybe_timepoint", "value": {"height": 7, "index": 1}},
            {"name": "call", "value": outer_open_call},
            {"name": "max_weight", "value": {"ref_time": 200, "proof_size": 20}},
        ],
    }

    class _NestedMultisigTransport(_FakeTransport):
        def __init__(self, pending_by_ms: dict[str, dict | None]):
            super().__init__(sudo_ss58=outer_ms.ss58_address, enabled=False, free_balance=0)
            self._pending = pending_by_ms

        async def query(self, module: str, storage_function: str, params=None, block_hash=None):
            if module == "Multisig" and storage_function == "Multisigs":
                ms_addr = (params or [""])[0]
                return self._pending.get(ms_addr)
            return await super().query(module, storage_function, params, block_hash)

    # Opening inner_ms before outer_ms is opened: DisabledPauseOnly + DisabledPauseOnly.
    t_open = _NestedMultisigTransport({inner_ms.ss58_address: None, outer_ms.ss58_address: None})
    mode_open = asyncio.run(
        t_open._sudo_override_mode_at(
            m1.ss58_address,
            "0x" + "aa" * 32,
            call=nested_open_call,
            pq_outer_signer=True,
            rotating_pq_outer_signer=True,
        )
    )
    assert mode_open == "disabled_pause_only"

    # Finalizing inner_ms to open outer_ms: Full + DisabledPauseOnly -> DisabledPauseOnly.
    t_fin_inner = _NestedMultisigTransport(
        {
            inner_ms.ss58_address: {
                "when": {"height": 7, "index": 1},
                "deposit": 100,
                "depositor": m1.ss58_address,
                "approvals": [m1.ss58_address],
            },
            outer_ms.ss58_address: None,
        }
    )
    mode_fin_inner = asyncio.run(
        t_fin_inner._sudo_override_mode_at(
            m2.ss58_address,
            "0x" + "aa" * 32,
            call=nested_finalize_inner_call,
            pq_outer_signer=True,
            rotating_pq_outer_signer=True,
        )
    )
    assert mode_fin_inner == "disabled_pause_only"
