#!/usr/bin/env python3
# Direct sudo runtime upgrade supporting both classical sr25519 Sudo keys and
# bound PQ keys (ml-dsa-44, ml-dsa-65, slh-dsa-shake-128s), detected at run time
# from PqKeys.PqKeyOf[sudo].
#
# Usage: DEPLOY_SEED=<seed-or-mnemonic> python deploy-wasm-pq.py <wsUrl> <wasmPath>
import asyncio
import sys

from bittensor import Client, calls, storage

from deploy_signer import fail, resolve_signer


async def main() -> None:
    if len(sys.argv) != 3:
        fail("Usage: DEPLOY_SEED=<seed> python deploy-wasm-pq.py <wsUrl> <wasmPath>")
    ws_url, wasm_path = sys.argv[1], sys.argv[2]

    async with Client(ws_url, fallback_endpoints=[], archive_endpoints=[]) as client:
        sudo = await client.query(storage.Sudo.Key)
        if not sudo:
            fail("On-chain Sudo.Key is not set")

        signer, mode = await resolve_signer(
            client,
            sudo,
            seed_env="DEPLOY_SEED",
            account_label="Sudo account",
        )
        print(f"Signing as Sudo {sudo} via {mode}")

        account = await client.query(storage.System.Account, [sudo])
        balance = ((account or {}).get("data") or {}).get("free", 0)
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
            signer,
            shielded=False,
            wait_for_inclusion=True,
            wait_for_finalization=True,
        )
        if not result.success:
            fail(f"Transaction failed with error: {result.message}")
        print(f"Transaction finalized at blockHash {result.block_hash}")


asyncio.run(main())
