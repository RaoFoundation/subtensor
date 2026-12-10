#!/usr/bin/env python3
"""Direct PQ-signed sudo runtime upgrade for devnet.

Reads the 24-word mnemonic for the Sudo account's bound ML-DSA-44 key from
``DEVNET_DEPLOY_SEED`` (never CLI args, never printed or logged), verifies the
on-chain Sudo key and its ML-DSA-44 binding, and submits:

    sudo.sudo(sudo.sudoUncheckedWeight(system.setCode(wasm), {0, 0}))
"""

from __future__ import annotations

import asyncio
import os
import sys
from pathlib import Path
from typing import Any

import bittensor_core

from bittensor._generated import calls, storage
from bittensor.client import Client
from bittensor.pq_migration import fingerprint, migration_transaction_payload
from bittensor.sp_core import ss58_decode

DEVNET_SUDO_SS58 = "5GpzQgpiAKHMWNSH3RN4GLf96GVTDct9QxYEFAY7LWcVzTbx"
SEED_ENV_VAR = "DEVNET_DEPLOY_SEED"


class MlDsa44SudoSigner:
    """In-memory ML-DSA-44 signer bound to the on-chain Sudo account."""

    is_pq_migration = True
    is_p384_rolling = False
    is_p384_transition = False
    _supports_p384_rolling = False

    def __init__(
        self,
        keypair: bittensor_core.MlDsa44PqMigrationKeypair,
        ss58_address: str,
    ) -> None:
        self.scheme = "ml-dsa-44"
        self.ss58_address = ss58_address
        self._account_id = bytes(ss58_decode(ss58_address))
        self.crypto_type = 8
        self.is_pq_commitment_reveal = False
        self._signer = keypair.signer(self._account_id)
        self._pq_public_key = bytes(keypair.public_key)

    @property
    def public_key(self) -> bytes:
        return self._account_id

    @property
    def pq_public_key(self) -> bytes:
        return self._pq_public_key

    def sign(self, payload: bytes) -> bytes:
        return bytes(self._signer.sign(payload))

    def sign_unsigned_extrinsic(self, unsigned: Any) -> bytes:
        if unsigned.public_key != self.public_key:
            raise ValueError("Prepared PQ transaction belongs to a different account")
        fields = (
            unsigned.call_data
            + unsigned.included_in_extrinsic
            + unsigned.included_in_signed_data
        )
        return self.sign(migration_transaction_payload(self.public_key, fields))


def _derive_sudo_keypair() -> bittensor_core.MlDsa44PqMigrationKeypair:
    seed_phrase = os.environ.get(SEED_ENV_VAR, "").strip()
    if not seed_phrase:
        raise SystemExit(f"{SEED_ENV_VAR} environment variable is not set")
    try:
        return bittensor_core.MlDsa44PqMigrationKeypair.from_mnemonic(seed_phrase)
    except Exception as exc:
        # Never re-emit the mnemonic or parser error text into CI logs.
        raise SystemExit(
            f"Failed to derive ML-DSA-44 key from {SEED_ENV_VAR} ({type(exc).__name__})"
        ) from None
    finally:
        seed_phrase = ""


async def _runtime_spec_version(client: Client) -> int:
    version = await client.substrate.rpc_request("state_getRuntimeVersion", [])
    return int(version["specVersion"])


async def deploy_wasm(ws_url: str, wasm_path: Path) -> None:
    if not wasm_path.is_file():
        raise SystemExit(f"WASM file not found: {wasm_path}")
    wasm_bytes = wasm_path.read_bytes()
    if not wasm_bytes:
        raise SystemExit(f"WASM file is empty: {wasm_path}")

    keypair = _derive_sudo_keypair()
    signer = MlDsa44SudoSigner(keypair, DEVNET_SUDO_SS58)
    print(f"Signer Sudo SS58: {signer.ss58_address}")
    print(f"ML-DSA-44 public key fingerprint: {fingerprint(signer.pq_public_key)}")
    print(f"WASM file size: {len(wasm_bytes)} bytes")

    async with Client(ws_url) as client:
        sudo_key = await client.query(storage.Sudo.Key)
        if sudo_key != DEVNET_SUDO_SS58:
            raise SystemExit(
                f"On-chain Sudo.Key ({sudo_key}) does not match expected {DEVNET_SUDO_SS58}"
            )

        ec_frozen = bool(await client.query(storage.PqKeys.EcFrozen))
        spec_before = await _runtime_spec_version(client)
        print(f"Spec version before: {spec_before} (EcFrozen={ec_frozen})")

        set_code_call = await client.compose(calls.System.set_code(code=wasm_bytes))
        unchecked_weight_call = await client.compose(
            calls.Sudo.sudo_unchecked_weight(
                call=set_code_call,
                weight={"ref_time": 0, "proof_size": 0},
            )
        )
        sudo_call = calls.Sudo.sudo(call=unchecked_weight_call)

        try:
            result = await client.submit_call(
                sudo_call,
                signer,
                shielded=False,
                wait_for_inclusion=True,
                wait_for_finalization=True,
            )
            result.raise_for_failure()
            print(
                f"Transaction finalized at blockHash {result.block_hash} "
                f"(extrinsic={result.extrinsic_id})"
            )
        except Exception as exc:
            # A runtime upgrade block emits System.Events with the pre-upgrade
            # runtime while state_getRuntimeVersion(block_hash) already reports
            # the new runtime; if that metadata shift broke event decoding, check
            # whether the on-chain specVersion actually advanced.
            spec_check = await _runtime_spec_version(client)
            if spec_check <= spec_before:
                raise SystemExit(f"Runtime upgrade failed: {exc}") from None
            print(
                f"Post-upgrade event decoding raised {type(exc).__name__}, "
                f"but on-chain specVersion advanced to {spec_check}"
            )

        spec_after = await _runtime_spec_version(client)
        print(f"Spec version after: {spec_after}")
        if spec_after <= spec_before:
            raise SystemExit(
                f"Spec version did not advance (before={spec_before}, after={spec_after})"
            )


def main() -> None:
    if len(sys.argv) != 3:
        raise SystemExit(
            f"Usage: {SEED_ENV_VAR}=<mnemonic> python deploy-wasm-pq.py <wsUrl> <wasmPath>"
        )
    ws_url = sys.argv[1]
    wasm_path = Path(sys.argv[2])
    asyncio.run(deploy_wasm(ws_url, wasm_path))


if __name__ == "__main__":
    main()
