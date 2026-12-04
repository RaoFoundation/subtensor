---
title: BTCLI post-quantum wallet migration interface
description: Prototype BTCLI workflow for deriving, binding, and using an ML-DSA-65 wallet linked to an existing Subtensor account.
---

# BTCLI migration interface (prototype only)

From a mnemonic wallet:

```console
btcli wallet migrate --wallet.name my_wallet --pq-wallet.name pq_wallet --type ml-dsa-65
```

From a raw 32-byte seed, supplied without exposing it in process arguments or shell history:

```console
btcli wallet migrate --wallet.name my_wallet --pq-wallet.name pq_wallet --type ml-dsa-65 --seed-stdin
```

1. Unlock `my_wallet` locally. Recover its BIP-39 entropy and password, or read exactly 32 raw seed bytes from standard input. Never print or transmit the secret.
2. For a mnemonic, derive `mini_secret = substrate_bip39.mini_secret_from_entropy(entropy, password)`. A raw seed is already the mini secret. Derive `xi = BLAKE2b-256(mini_secret || b"bittensor/ml-dsa-65")`, generate ML-DSA-65 from that ξ and save the encrypted PQ wallet as `pq_wallet`. Confirm the displayed key fingerprint.
3. Fetch the genesis hash and query `PqKeyOf[address]`; abort if a binding already exists. Build the C-only mini-secret proof for the 98-byte journal `(address, Sr25519, MlDsa65, BLAKE2b-256(pq_public), genesis_hash)` with the local RISC Zero prover. Mnemonic PBKDF2 happens on the host before proving; the guest receives only the mini secret. Raw-seed keys use the identical statement. The default chain uses `DisabledVerifier`; the `risc0-verifier` feature is required for real migration proofs. Unsigned migrations pay no fee, and only four succeed per block; retry in a later block if the cap is reached.
4. Submit `PqKeys.migrate_with_proof` unsigned. Re-read the binding and verify its exact public key before recording locally `pq_wallet controls address X`.
5. Custody and derived keys that cannot supply the base mini secret may use `bind_with_ec_signature` instead while unfrozen.

Future transfer behavior:

```console
btcli wallet transfer --wallet.name my_wallet    # classical signer: rejected after binding
btcli wallet transfer --wallet.name pq_wallet    # PQ signer for the same AccountId: accepted
```

The PQ wallet needs a local address link; it is not a different on-chain account. It must sign the full call/extension/implicit payload with the specified ML-DSA context, encode signature variant 3, and carry the ordinary address. Do not infer authorization merely from a local wallet file: always check the chain binding.

A repeated `--wallet.name my_wallet --wallet.name pq_wallet` is not a second wallet parameter. `argparse` normally keeps only the last occurrence of an optional argument (or appends strings with a custom action); it cannot infer which is the source and destination. A separate `--pq-wallet.name` destination namespace avoids ambiguity and prevents accidental migration of the wrong account.

Sketch only; names below are illustrative and not a working SDK integration:

```python
def migrate(old_wallet, pq_name, raw_seed=None):
    if raw_seed is None:
        entropy, password = old_wallet.bip39_entropy_and_password()
        mini_secret = substrate_bip39.mini_secret_from_entropy(entropy, password)
    else:
        assert len(raw_seed) == 32
        mini_secret = raw_seed
    xi = blake2b(mini_secret + b"bittensor/ml-dsa-65", digest_size=32).digest()
    pq = MlDsa65Wallet.from_xi(xi).save_encrypted(pq_name)
    genesis = node.genesis_hash()
    assert node.query("PqKeys", "PqKeyOf", old_wallet.address) is None
    journal = (old_wallet.address + b"\x00\x01"
               + blake2b(pq.public, digest_size=32).digest() + genesis)
    assert len(journal) == 98
    proof = prover.prove_mini_secret(witness=mini_secret, journal=journal)
    node.submit_unsigned("PqKeys", "migrate_with_proof", {
        "address": old_wallet.address, "scheme": "MlDsa65",
        "pq_public": pq.public, "proof": proof,
    })
    wait_until(lambda: node.binding(old_wallet.address).public == pq.public)
    pq.save_address_link(old_wallet.address)
    zeroize(mini_secret, xi)
```
