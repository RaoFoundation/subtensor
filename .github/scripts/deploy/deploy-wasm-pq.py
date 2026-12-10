#!/usr/bin/env python3
# Direct sudo runtime upgrade signed with the ML-DSA-44 PQ key bound to the
# Sudo account (devnet). Same flow as deploy-wasm.js; only the signing key
# differs. The key is derived from its mnemonic exactly like
# `btcli wallet regen-pq --type ml-dsa-44`.
#
# Usage: DEPLOY_SEED=<24-word mnemonic> python deploy-wasm-pq.py <wsUrl> <wasmPath>
import asyncio
import os
import sys

import bittensor_core
from bittensor import Client, calls, storage
from bittensor.pq_migration import PqMigrationSigner, normalize_scheme, public_bytes, ss58_decode


class MnemonicPqSigner(PqMigrationSigner):
    """The SDK's PQ signer over an in-memory ML-DSA-44 key bound to `ss58`."""

    def __init__(self, key, ss58: str):
        self.role = "coldkey"
        self.scheme = "ml-dsa-44"
        self.crypto_type = 8
        self.is_p384_rolling = self._supports_p384_rolling = False
        self.ss58_address = ss58
        self._unlock_options = {}
        self._wallet = None
        self._signer = key.signer(ss58_decode(ss58))
        self.cached_index = 0


def fail(message: str) -> None:
    print(message, file=sys.stderr)
    sys.exit(1)


async def main() -> None:
    if len(sys.argv) != 3:
        fail("Usage: DEPLOY_SEED=<seed> python deploy-wasm-pq.py <wsUrl> <wasmPath>")
    ws_url, wasm_path = sys.argv[1], sys.argv[2]
    if not os.environ.get("DEPLOY_SEED"):
        fail("DEPLOY_SEED environment variable is not set")
    try:
        key = bittensor_core.MlDsa44PqMigrationKeypair.from_mnemonic(
            os.environ["DEPLOY_SEED"].strip()
        )
    except Exception:
        fail("DEPLOY_SEED is not a valid mnemonic")

    async with Client(ws_url, fallback_endpoints=[], archive_endpoints=[]) as client:
        # The signer is the on-chain Sudo key, and the derived key must be the
        # ML-DSA-44 key bound to it.
        sudo = await client.query(storage.Sudo.Key)
        bound = await client.query(storage.PqKeys.PqKeyOf, [sudo])
        if (
            not isinstance(bound, dict)
            or normalize_scheme(bound.get("scheme", "")) != "ml-dsa-44"
            or public_bytes(bound.get("public", b"")) != bytes(key.public_key)
        ):
            fail(f"DEPLOY_SEED is not the ML-DSA-44 key bound to the Sudo account {sudo}")

        balance = (await client.query(storage.System.Account, [sudo]))["data"]["free"]
        print(f"Balance of {sudo}: {balance}")
        if not balance:
            fail(
                "Account balance is zero. Please ensure the correct key is used and the "
                "account has sufficient funds."
            )

        with open(wasm_path, "rb") as handle:
            wasm = handle.read()
        print(f"WASM file size: {len(wasm)} bytes")
        print(f"Spec version before: {await client.spec_version()}")

        set_code = await client.compose(calls.System.set_code(code=wasm))
        unchecked = await client.compose(
            calls.Sudo.sudo_unchecked_weight(
                call=set_code, weight={"ref_time": 0, "proof_size": 0}
            )
        )
        result = await client.submit_call(
            calls.Sudo.sudo(call=unchecked),
            MnemonicPqSigner(key, sudo),
            shielded=False,
            wait_for_inclusion=True,
            wait_for_finalization=True,
        )
        if not result.success:
            fail(f"Transaction failed with error: {result.message}")
        print(f"Transaction finalized at blockHash {result.block_hash}")


asyncio.run(main())
