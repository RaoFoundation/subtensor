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
2. For pre-freeze EC opt-in (`btcli wallet migrate --type ml-dsa-65|slh-dsa-shake-128s|ml-dsa-44|p384-rolling`), submit the signed binding directly while `EcFrozen` is `false` (or bind a **single-key** Sudo account such as devnet/testnet with `btcli wallet bind-sudo-pq --type ml-dsa-44`; **never** run `bind-sudo-pq` when `Sudo.Key` is a multisig — see below). For emergency post-freeze ZK migration (`btcli wallet migrate --zk` / `--ledger` or `btcli evm migrate`), once Sudo enables `EcFrozen`, derive the deterministic `HashedAccounts` V1 rotating seed (`hashed-sr25519` [default] or `hashed-ed25519`), build the local RISC Zero proof committing to `(address, classical_scheme, target_alg, hashed_v1_commitment_hash(descriptor), genesis_hash)`, and submit `PqKeys.migrate_with_proof` / `migrate_with_seed_proof` / `migrate_h160_with_proof` unsigned. Unsigned migrations pay no fee, and only four succeed per block; retry in a later block if the cap is reached.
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

## Sudo PQ migration: single-key vs. multisig Sudo

Choose the procedure matching how `Sudo.Key` is controlled on chain:

### Single-key Sudo (devnet / testnet)

When `Sudo.Key` is a single keypair account, bind a PQ key directly to it through `Sudo.sudo(PqKeys.bind_sudo_pq_key(...))` (call index 15). `btcli wallet bind-sudo-pq` verifies that the active `--wallet.name` address equals `Sudo.Key` and writes `PqKeys.PqKeyOf[sudo]`.

To keep a single-key Sudo PQ key you can restore (for example to share the mnemonic with co-operators), create the PQ wallet from a mnemonic first, then bind that existing wallet:

```console
# Create a PQ wallet from a fresh 24-word mnemonic (printed once), linked to the Sudo address.
btcli wallet new-pq --wallet.name sudo --pq-wallet.name sudo_pq --type ml-dsa-44

# Restore the same PQ wallet from the mnemonic (prompted without echo) on another machine.
btcli wallet regen-pq --wallet.name sudo --pq-wallet.name sudo_pq --type ml-dsa-44

# Bind the existing PQ wallet to the single-key Sudo account (signed by the classical Sudo key).
btcli wallet bind-sudo-pq --wallet.name sudo --pq-wallet-name sudo_pq --use-existing
```

On a machine without the Sudo coldkey, run `btcli wallet regen-coldkeypub --address <sudo ss58>` first so `--wallet.name sudo` can supply the linked address.

### Multisig Sudo (mainnet 2-of-3)

**NEVER run `btcli wallet bind-sudo-pq` or `PqKeys.bind_sudo_pq_key` when `Sudo.Key` is a multisig** (such as mainnet's 2-of-3 triumvirate multisig). `bind_sudo_pq_key` writes `PqKeys.PqKeyOf` directly on the `Sudo.Key` address; `HashedMultisigPolicy::allows_multisig_dispatch` returns `!PqKeys::is_bound(multisig) && !PqKeys::is_migrated(multisig)` (`DispatchError::Other("MultisigAccountBound")`), and `pallet-pq-keys` has no unbind. Binding `PqKeyOf` on the multisig address permanently disables multisig dispatch for that address—breaking direct 2-of-3 Sudo governance and the second approval of mainnet's 2-of-2 deployment multisig proxy (`SudoUncheckedSetCode`).

Instead, migrate a multisig Sudo by migrating its individual signers and registering the multisig's `HashedAccounts.DerivedAuthorities` record:

1. **Each signatory binds or migrates their own account** to a non-ECC PQ key (for mainnet's 2-of-3, at least 2 of the 3 signers; generally the freeze check needs at least `threshold` signers that can authorize during the freeze):
   - **Pre-freeze (`EcFrozen` is `false`):** each signer runs `btcli wallet migrate --wallet.name <signer> --pq-wallet.name <signer_pq> --type ml-dsa-65|slh-dsa-shake-128s|ml-dsa-44`, submitting `PqKeys.bind_with_commitment` (`ml-dsa-65`) or `PqKeys.bind_with_ec_signature` (`slh-dsa-shake-128s`, `ml-dsa-44`). Both calls reject once `EcFrozen` is `true`.
   - **Post-freeze (`EcFrozen` is `true`):** EC-signed binding is unavailable. Signers use unsigned proof migration via `btcli wallet migrate --zk` (or `--ledger`) with `--type ml-dsa-65`, submitting `PqKeys.migrate_with_commitment` / `PqKeys.migrate_with_seed_commitment` (recording a `PqCommitmentOf` entry with `KeyAlg::MlDsa65`).
   - **Excluded schemes:** V1 rotating migrations (`hashed-sr25519` / `hashed-ed25519`, which submit `migrate_with_proof` / `migrate_with_seed_proof` into `PqKeys.MigratedAccounts`) and `p384-rolling` commitments do **not** satisfy the non-ECC PQ requirement for `Sudo.Key` freeze checks.
2. **Register the multisig in `HashedAccounts.DerivedAuthorities` through its own quorum:**
   - There is no dedicated `btcli` command that submits derived multisig registration (`btcli multisig add` reports `"registration required"` and notes `"Approve protection_call(deposit_payer=...) through the multisig quorum"` for eligible legacy groups).
   - Compose the registration call using the SDK helper `await multisig.protection_call(deposit_payer=<final_approver_ss58>)` (in `bittensor.multisig.Multisig`; refuses `safe`-mode multisigs), or construct the extrinsic directly:
     - `HashedAccounts.register_derived(descriptor)` (call index `2`), or
     - `HashedAccounts.register_derived_sponsored(descriptor, deposit_payer)` (call index `3`),
     where `descriptor` is `{"Multisig": {"threshold": <threshold>, "signatories": <sorted_signatories>}}` for the legacy multisig account `blake2_256(b"modlpy/utilisuba" ++ signatories ++ threshold)`.
   - Because `HashedAuth` requires multisig consent (`account == sponsor`) and `register_derived_sponsored` checks `origin == descriptor.account_id()`, the multisig **itself** must dispatch this call through its own quorum (the final approving signer pays the deposit when using `register_derived_sponsored`). Registration requires `HashedAccounts` to be enabled unless executing under a full Sudo override; replaying the call with the same descriptor succeeds without charging a second deposit, and `HashedAccounts.check_derived(descriptor)` (call index `4`) checks an existing record.

#### Recovery if `bind_sudo_pq_key` was run on a multisig Sudo

If `PqKeys.bind_sudo_pq_key` was mistakenly executed on a multisig `Sudo.Key`, the old multisig address cannot regain multisig dispatch (there is no unbind). Have the holder of the bound PQ key in `PqKeys.PqKeyOf[sudo]` submit `Sudo.sudo(Sudo.set_key(new_sudo))` pointing to a **fresh** multisig address—derived with a different signatory set, threshold, or `safe` mode (`subtensor_hashed::safe::safe_derived_account` rather than `blake2_256("modlpy/utilisuba", signatories, threshold)`; note that if `EcFrozen` is already `true`, `ensure_key_change` requires the replacement `new_sudo` to already satisfy the freeze check)—and then re-create the 2-of-2 deployment multisig's `SudoUncheckedSetCode` proxy on the new Sudo key.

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
