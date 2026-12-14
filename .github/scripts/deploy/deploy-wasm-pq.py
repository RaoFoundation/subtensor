#!/usr/bin/env python3
# Direct sudo runtime upgrade supporting both classical sr25519 Sudo keys and
# bound PQ keys (ml-dsa-44, ml-dsa-65, slh-dsa-shake-128s), detected at run time
# from PqKeys.PqKeyOf[sudo].
#
# Usage: DEPLOY_SEED=<seed> python deploy-wasm-pq.py [--js-output] <wsUrl> <wasmPath>
import asyncio
import sys

from bittensor import Client, calls, storage

from deploy_signer import fail, require_seed, resolve_signer, submit_and_watch


def _parse_args(argv: list[str]) -> tuple[bool, str, str]:
    js_output = False
    positional: list[str] = []
    for arg in argv:
        if arg == "--js-output":
            js_output = True
        elif arg.startswith("-"):
            fail("Usage: DEPLOY_SEED=<seed> python deploy-wasm-pq.py <wsUrl> <wasmPath>")
        else:
            positional.append(arg)
    if len(positional) != 2 or not positional[0] or not positional[1]:
        fail("Usage: DEPLOY_SEED=<seed> python deploy-wasm-pq.py <wsUrl> <wasmPath>")
    return js_output, positional[0], positional[1]


async def main(js_output: bool, ws_url: str, wasm_path: str) -> None:
    async with Client(ws_url, fallback_endpoints=[], archive_endpoints=[]) as client:
        sudo = await client.query(storage.Sudo.Key)
        if not sudo:
            fail("On-chain Sudo.Key is not set")

        signer, _mode = await resolve_signer(
            client,
            sudo,
            seed_env="DEPLOY_SEED",
            account_label="Sudo account",
        )

        account = await client.query(storage.System.Account, [sudo])
        balance = int(((account or {}).get("data") or {}).get("free", 0))
        print(f"Balance of {sudo}: {balance}")
        if not balance:
            fail(
                "Account balance is zero. Please ensure the correct key is used and the "
                "account has sufficient funds."
            )

        with open(wasm_path, "rb") as handle:
            wasm = handle.read()
        size_label = "WASM file size (hex)" if js_output else "WASM file size"
        print(f"{size_label}: {len(wasm)} bytes")
        print(f"Spec version before: {await client.spec_version()}")

        set_code = await client.compose(calls.System.set_code(code=wasm))
        unchecked = await client.compose(
            calls.Sudo.sudo_unchecked_weight(
                call=set_code, weight={"ref_time": 0, "proof_size": 0}
            )
        )
        sudo_call = calls.Sudo.sudo(call=unchecked)

        if not js_output:
            result = await client.submit_call(
                sudo_call,
                signer,
                shielded=False,
                wait_for_inclusion=True,
                wait_for_finalization=True,
            )
            if not result.success:
                fail(f"Transaction failed with error: {result.message}")
            print(f"Transaction finalized at blockHash {result.block_hash}")
            return

        def on_in_block(in_result, _report) -> None:
            print(f"Transaction included at blockHash {in_result.block_hash}", flush=True)

        result, final_report = await submit_and_watch(
            client,
            sudo_call,
            signer,
            on_in_block=on_in_block,
        )
        print(f"Transaction finalized at blockHash {result.block_hash}", flush=True)
        spec_version_after = await (await client.at(final_report.block_number)).spec_version()
        print(f"Spec version after: {spec_version_after}")


def _run() -> None:
    js_output, ws_url, wasm_path = _parse_args(sys.argv[1:])
    require_seed("DEPLOY_SEED")
    try:
        asyncio.run(main(js_output, ws_url, wasm_path))
    except Exception as error:
        if js_output:
            fail(f"Unhandled error: {error}")
        raise


_run()
