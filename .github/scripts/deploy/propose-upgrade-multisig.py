#!/usr/bin/env python3
# Mainnet runtime upgrade proposal. The CI key is one half of a 2-of-2
# deployment multisig (CI key + sudo multisig) which holds a
# SudoUncheckedSetCode proxy on the chain's sudo key. This script submits
# CI's approve_as_multi half, signing classically (sr25519) or with a bound
# ML-DSA-44 PQ key depending on PqKeys.PqKeyOf[ci_address].
#
# Usage:
#   CI_SEED=<mnemonic-or-uri> [CI_PQ_SEED=<24-word mnemonic>] \
#     python propose-upgrade-multisig.py <wsUrl> <wasmPath> [blobOutPath]
import asyncio
import json
import os
import sys
from typing import Any

from bittensor import Client, calls, constants, storage
from bittensor.pq_migration import ss58_decode

from deploy_signer import fail, load_classical_sr25519, resolve_signer


def _proxy_type_name(raw_proxy_type: Any) -> str:
    if isinstance(raw_proxy_type, dict):
        return str(next(iter(raw_proxy_type), ""))
    return str(raw_proxy_type or "")


async def main() -> None:
    if len(sys.argv) not in (3, 4):
        fail(
            "Usage: CI_SEED=<seed> [CI_PQ_SEED=<mnemonic>] "
            "python propose-upgrade-multisig.py <wsUrl> <wasmPath> [blobOutPath]"
        )
    ws_url = sys.argv[1]
    wasm_path = sys.argv[2]
    blob_file_path = sys.argv[3] if len(sys.argv) > 3 else "./proxy_proxy_blob.hex"

    ci_address_env = os.environ.get("CI_ADDRESS", "").strip()
    if ci_address_env:
        ci_address = ci_address_env
        classical_key = None
    else:
        classical_key = load_classical_sr25519("CI_SEED")
        ci_address = classical_key.ss58_address

    print(f"CI key address (fee payer + multisig depositor): {ci_address}")

    async with Client(ws_url, fallback_endpoints=[], archive_endpoints=[]) as client:
        signer, mode = await resolve_signer(
            client,
            ci_address,
            classical_env="CI_SEED",
            pq_env="CI_PQ_SEED",
            allow_classical_env_for_pq=False,
            classical_keypair=classical_key,
            account_label="CI account",
        )
        print(f"Signing CI multisig approval via {mode}")

        sudo_key = await client.query(storage.Sudo.Key)
        if not sudo_key:
            fail("On-chain Sudo.Key is not set")

        multisig = await client.multisig([ci_address, sudo_key], 2)
        multisig_address = multisig.address

        proxy_entry = await client.query(storage.Proxy.Proxies, [sudo_key])
        proxies = (proxy_entry or ([], 0))[0]
        if not proxies:
            fail(f"Sudo key {sudo_key} does not have any proxies")
        multisig_bytes = bytes(ss58_decode(multisig_address))
        correct_proxies = [
            entry
            for entry in proxies
            if bytes(ss58_decode(str(entry.get("delegate")))) == multisig_bytes
            and _proxy_type_name(entry.get("proxy_type")) == "SudoUncheckedSetCode"
            and int(entry.get("delay") or 0) == 0
        ]
        if not correct_proxies:
            fail(
                f"Sudo key {sudo_key} does not have a proxy matching the deployment "
                f"multi-sig address {multisig_address}: {json.dumps(proxies, default=str)}"
            )

        account = await client.query(storage.System.Account, [ci_address])
        free = int(((account or {}).get("data") or {}).get("free", 0))
        deposit_base = int(await client.constant(constants.Multisig.DepositBase))
        deposit_factor = int(await client.constant(constants.Multisig.DepositFactor))
        required = deposit_base + 2 * deposit_factor
        print(f"CI key free balance: {free} rao; multisig deposit needed: {required} rao (+ fee)")
        if free < required:
            fail(
                f"CI key {ci_address} has {free} rao free but needs at least "
                f"{required} rao for the multisig deposit plus fees — fund it and re-run"
            )

        with open(wasm_path, "rb") as handle:
            wasm = handle.read()
        print(f"WASM file size (hex): {len(wasm)} bytes")

        spec_version_before = int(await client.spec_version())
        print(f"Spec version before: {spec_version_before}")

        set_code = await client.compose(calls.System.set_code(code=wasm))
        unchecked = await client.compose(
            calls.Sudo.sudo_unchecked_weight(
                call=set_code, weight={"ref_time": 50_000_000_000, "proof_size": 0}
            )
        )
        proxy_proxy = await client.compose(
            calls.Proxy.proxy(real=sudo_key, force_proxy_type=None, call=unchecked)
        )

        call_hash = "0x" + proxy_proxy.call_hash.hex()
        print(f"Call hash for multi-sig: {call_hash}")

        encoded_blob = "0x" + proxy_proxy.data.hex()
        with open(blob_file_path, "w") as handle:
            handle.write(encoded_blob)
        print(f"Raw bytes of uncheckedWeight blob written to: {blob_file_path}")

        multisig_proposal = calls.Multisig.approve_as_multi(
            threshold=2,
            other_signatories=[sudo_key],
            maybe_timepoint=None,
            call_hash=proxy_proxy.call_hash,
            max_weight={"ref_time": 50_000_000_000, "proof_size": 0},
        )

        print(f"Submitting multi-sig proposal on behalf of {multisig_address}...")
        result = await client.submit_call(
            multisig_proposal,
            signer,
            shielded=False,
            wait_for_inclusion=True,
            wait_for_finalization=True,
        )
        if not result.success:
            fail(f"Transaction failed with error: {result.message}")
        if not result.block_hash or not result.extrinsic_id:
            fail("Transaction succeeded without block hash or extrinsic ID")

        block_hash = result.block_hash
        height_str, index_str = result.extrinsic_id.split("-", 1)
        block_height = int(height_str)
        extrinsic_index = int(index_str)

        print(f"Transaction finalized at blockHash: {block_hash}")
        print(f"Extrinsic index for timepoint: {extrinsic_index}")
        print(f"Block height: {block_height}")

        summary = f"""
## Multi-sig Transaction Details

| **Name** | **Value** |
| ---------| ----------|
| **Multi-sig Address** | `{multisig_address}` |
| **Call Hash** | `{call_hash}` |
| **Block Hash** | `{block_hash}` |
| **Block Height** | `{block_height}` |
| **Extrinsic Index** | `{extrinsic_index}` |


## Info for Signers

### Call Hash
```
{call_hash}
```

### Included in Block

| **Name** | **Value** |
| ---------| ----------|
| **Block Hash** | `{block_hash}` |
| **Block Height** | `{block_height}` |


### Max Weight
```json
{{
"refTime": 50000000000,
"proofSize": 0
}}
```

## Next Steps
1. First signer uses call hash, max weight, and null timepoint to approveAsMulti, noting the resulting timepoint by
checking Developer -> Chain info, selecting multi-sig, and entering the call hash to see the current expected timepoint.
3. Any interior signers use the call hash and the timepoint of the first signer to approveAsMulti.
4. Once everyone has signed, a signer uses the call hash and timepoint _of the first approval_ to `asMulti` the call.
Note that this should be Multi-sig > AsMulti > sudo > sudoUncheckedWeight > system > setCode, and should use the subtensor
blob artifact provided by the CI.
5. If everything worked, spec version will bump.
"""

        step_summary = os.environ.get("GITHUB_STEP_SUMMARY")
        if step_summary:
            with open(step_summary, "a") as handle:
                handle.write(summary)

        pending_release = {
            "callHash": call_hash,
            "blockHash": block_hash,
            "blockHeight": block_height,
            "extrinsicIndex": extrinsic_index,
            "multisigAddress": multisig_address,
            "ciAddress": ci_address,
            "sudoKey": sudo_key,
            "specVersionBefore": spec_version_before,
        }
        with open("pending-release.json", "w") as handle:
            json.dump(pending_release, handle, indent=2)

        github_output = os.environ.get("GITHUB_OUTPUT")
        if github_output:
            with open(github_output, "a") as handle:
                handle.write(
                    f"call_hash={call_hash}\n"
                    f"block_height={block_height}\n"
                    f"extrinsic_index={extrinsic_index}\n"
                )


asyncio.run(main())
