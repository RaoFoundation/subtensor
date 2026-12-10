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
2. For pre-freeze EC opt-in (`btcli wallet migrate --type ml-dsa-65|slh-dsa-shake-128s|ml-dsa-44|p384-rolling`), submit the signed binding directly while `EcFrozen` is `false` (or bind Sudo with `btcli wallet bind-sudo-pq --type ml-dsa-44`). For emergency post-freeze ZK migration (`btcli wallet migrate --zk` / `--ledger` or `btcli evm migrate`), once Sudo enables `EcFrozen`, derive the deterministic `HashedAccounts` V1 rotating seed (`hashed-sr25519` [default] or `hashed-ed25519`), build the local RISC Zero proof committing to `(address, classical_scheme, target_alg, hashed_v1_commitment_hash(descriptor), genesis_hash)`, and submit `PqKeys.migrate_with_proof` / `migrate_with_seed_proof` / `migrate_h160_with_proof` unsigned. Unsigned migrations pay no fee, and only four succeed per block; retry in a later block if the cap is reached.
3. Re-read `PqKeys.MigratedAccounts` (and `HashedAccounts.Accounts`) for V1 rotating migrations — or `PqKeyOf` / `PqCommitmentOf` for PQ bindings — before using the saved wallet on the permanent address.
4. Commitment migration paths (`--type ml-dsa-65` / `p384-rolling` via `*_with_commitment`) and custody/derived-key binding (`bind_with_ec_signature` while unfrozen) remain available.
5. Accounts that lost their seed after an EC freeze, Safes / EVM smart contracts, and `EvmAlias` / `HashedAccounts` accounts can be recovered through root governance (`PqKeys.governance_recover`) using `btcli wallet recover-pq`:

```console
# Step 1 (Account / Safe owner, no sudo required): generate a local encrypted PQ wallet
# linked to the target SS58 or 0x H160 and print the public key for governance.
btcli wallet recover-pq \
  --target 0x1111111111111111111111111111111111111111 \
  --pq-wallet.name safe_pq \
  --type ml-dsa-65 \
  --generate-pq \
  --prepare-only

# Step 2 (Root governance / Sudo): bind the owner-supplied PQ public key on-chain.
btcli wallet recover-pq \
  --wallet.name sudo_pq \
  --target 0x1111111111111111111111111111111111111111 \
  --type ml-dsa-65 \
  --pq-public 0x<1952-byte-ml-dsa-65-or-32-byte-slh-public-key>
```

Both `--target <ss58>` (`RecoveryTarget::Native`) and `--target 0x<h160>` (`RecoveryTarget::H160`, resolving `HashedAccounts.EvmAliases` automatically and preserving Safe contract bytecode) are supported for `ml-dsa-65` and `slh-dsa-shake-128s`. After recovery, use `btcli wallet transfer --wallet.name <pq_wallet>` for native transactions and `btcli evm transfer --pq-wallet.name <pq_wallet>` / `btcli evm call --pq-wallet.name <pq_wallet>` for recovered EOAs, Safes, and `EvmAlias` H160s.

To keep a Sudo PQ key you can restore (for example to share the mnemonic with co-operators), create the PQ wallet from a mnemonic first, then bind that existing wallet:

```console
# Create a PQ wallet from a fresh 24-word mnemonic (printed once), linked to the Sudo address.
btcli wallet new-pq --wallet.name sudo --pq-wallet.name sudo_pq --type ml-dsa-44

# Restore the same PQ wallet from the mnemonic (prompted without echo) on another machine.
btcli wallet regen-pq --wallet.name sudo --pq-wallet.name sudo_pq --type ml-dsa-44

# Bind the existing PQ wallet to the Sudo account (signed by the classical Sudo key).
btcli wallet bind-sudo-pq --wallet.name sudo --pq-wallet-name sudo_pq --use-existing
```

On a machine without the Sudo coldkey, run `btcli wallet regen-coldkeypub --address <sudo ss58>` first so `--wallet.name sudo` can supply the linked address.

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
