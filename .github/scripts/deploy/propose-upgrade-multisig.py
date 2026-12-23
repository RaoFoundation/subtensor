#!/usr/bin/env python3
# Mainnet runtime upgrade proposal. The CI key is one half of a 2-of-2
# deployment multisig (CI key + sudo multisig) which holds a
# SudoUncheckedSetCode proxy on the chain's sudo key. This script submits
# CI's approve_as_multi half, signing classically (sr25519) or with a bound PQ
# key (ml-dsa-44, ml-dsa-65, slh-dsa-shake-128s) depending on PqKeys.PqKeyOf[ci_address].
#
# Usage: CI_SEED=<seed-or-mnemonic> python propose-upgrade-multisig.py <wsUrl> <wasmPath> [blobOutPath]
#        CI_SEED=<seed-or-mnemonic> python propose-upgrade-multisig.py --check <wsUrl>
# --check stops before the wasm is read: it only verifies that the key, its
# multisig proxy and its balance allow the proposal, and submits nothing.
import asyncio
import hashlib
import json
import os
import subprocess
import sys
from typing import Any

from bittensor import Client, calls, constants, storage
from bittensor.pq_migration import ss58_decode
from bittensor.sp_core import CRYPTO_SR25519, Keypair

from deploy_signer import _optional_query, fail, require_seed, resolve_signer, submit_and_watch

_DEPLOY_DIR = os.path.dirname(os.path.abspath(__file__))


def js_keyring_keypair() -> Any:
    """The sr25519 key propose-upgrade-multisig.js used for CI_SEED.

    derive-ci-key.js runs the JS script's exact keyring.addFromUri(CI_SEED)
    with the npm ci-pinned @polkadot packages and returns the key over a pipe,
    so the CI account is derived by the same code as before. Returns None when
    addFromUri rejects CI_SEED.
    """
    try:
        proc = subprocess.run(
            ["node", os.path.join(_DEPLOY_DIR, "derive-ci-key.js")],
            cwd=_DEPLOY_DIR,
            capture_output=True,
            text=True,
            check=False,
        )
    except OSError:
        fail("node is required to derive the CI key (derive-ci-key.js)")
    if proc.returncode == 3:
        return None
    if proc.returncode != 0:
        fail(
            f"derive-ci-key.js failed (exit {proc.returncode}); "
            "run npm ci in .github/scripts/deploy"
        )
    try:
        derived = json.loads(proc.stdout)
        secret = bytes.fromhex(derived["secretKey"].removeprefix("0x"))
        public = bytes.fromhex(derived["publicKey"].removeprefix("0x"))
        address = str(derived["address"])
    except Exception:
        fail("unexpected output from derive-ci-key.js")
    # @polkadot/keyring keeps the schnorrkel secret in ed25519 form (key scalar
    # times the cofactor 8); sp_core takes the canonical scalar.
    scalar = int.from_bytes(secret[:32], "little")
    if len(secret) != 64 or scalar % 8:
        fail("unexpected secret key from derive-ci-key.js")
    canonical = (scalar >> 3).to_bytes(32, "little") + secret[32:]
    try:
        keypair = Keypair.create_from_private_key(canonical.hex(), CRYPTO_SR25519)
    except Exception:
        fail("derive-ci-key.js returned an invalid sr25519 secret key")
    if bytes(keypair.public_key) != public or bytes(ss58_decode(keypair.ss58_address)) != bytes(
        ss58_decode(address)
    ):
        fail("derive-ci-key.js secret key does not match its address")
    return keypair


def _proxy_type_name(raw_proxy_type: Any) -> str:
    if isinstance(raw_proxy_type, dict):
        return str(next(iter(raw_proxy_type), ""))
    return str(raw_proxy_type or "")


async def main() -> None:
    args = sys.argv[1:]
    check_only = args[:1] == ["--check"]
    if check_only:
        args = args[1:]
    if len(args) not in ((1,) if check_only else (2, 3)) or not all(args[:2]):
        fail(
            "Usage: CI_SEED=<seed> python propose-upgrade-multisig.py "
            "(--check <wsUrl> | <wsUrl> <wasmPath> [blobOutPath])"
        )
    ws_url = args[0]
    require_seed("CI_SEED")

    # Like propose-upgrade-multisig.js: the CI account is whatever CI_SEED
    # derives as sr25519 (keyring.addFromUri(CI_SEED).address), derived by
    # that same JS call.
    js_keypair = js_keyring_keypair()
    ci_address = js_keypair.ss58_address if js_keypair is not None else ""
    # An independently generated PQ mnemonic does not derive the CI account, so
    # the public MAINNET_CI_ADDRESS names it once that account is PQ-bound.
    configured_address = os.environ.get("MAINNET_CI_ADDRESS", "").strip()

    async with Client(ws_url, fallback_endpoints=[], archive_endpoints=[]) as client:
        if configured_address and configured_address != ci_address:
            bound = await _optional_query(client, storage.PqKeys.PqKeyOf, [configured_address])
            if bound is not None:
                ci_address = configured_address
        if not ci_address:
            fail("CI_SEED is not a valid classical sr25519 seed or URI")
        print(f"CI key address (fee payer + multisig depositor): {ci_address}")

        signer, _mode = await resolve_signer(
            client,
            ci_address,
            seed_env="CI_SEED",
            account_label="CI account",
            classical_signer=js_keypair,
        )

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

        if check_only:
            print("The CI key can submit the proposal. Nothing was submitted.")
            return

        wasm_path = args[1]
        blob_file_path = (args[2] if len(args) > 2 else "") or "./proxy_proxy_blob.hex"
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

        print(f"Submitting multi-sig proposal on behalf of {multisig_address}...", flush=True)

        async def on_in_block(block_hash: str, extrinsic_hash: str) -> None:
            print(f"Transaction included at blockHash: {block_hash}", flush=True)

            session = client._substrate.raw._session
            block = await session.request("chain_getBlock", [block_hash])
            extrinsics = ((block or {}).get("block") or {}).get("extrinsics") or []
            extrinsic_index = next(
                (
                    idx
                    for idx, ext_hex in enumerate(extrinsics)
                    if "0x"
                    + hashlib.blake2b(
                        bytes.fromhex(ext_hex.removeprefix("0x")), digest_size=32
                    ).hexdigest()
                    == extrinsic_hash
                ),
                -1,
            )

            header = ((block or {}).get("block") or {}).get("header")
            if not isinstance(header, dict):
                header = await session.request("chain_getHeader", [block_hash])
            block_height = int(header["number"], 16)

            print(f"Extrinsic index for timepoint: {extrinsic_index}", flush=True)
            print(f"Block height: {block_height}", flush=True)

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

        finalized_hash = await submit_and_watch(
            client,
            multisig_proposal,
            signer,
            on_in_block=on_in_block,
        )
        print(f"Transaction finalized at blockHash {finalized_hash}", flush=True)


asyncio.run(main())
