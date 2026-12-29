---
title: Canonical bridge architecture
description: The architecture of the canonical bridge between Bittensor and EVM chains (Base, Ethereum). The parts on each chain, who signs and who pays, how an order and an answer travel, and where each part lives in the code.
---

# Canonical bridge architecture

This page is the map of the bridge: its parts, the trust between them, and the path of
one order. [`canonical-rails.md`](./canonical-rails.md) is the full design. It gives the
rules of each part and the decisions behind them, and this page points into it.
[`AUDIT.md`](https://github.com/RaoFoundation/subtensor/blob/main/AUDIT.md) lists the
trust assumptions and the known risks.

## 1. The shape

The bridge is hub and spoke.

- **The hub** is Bittensor. It settles every order and holds every asset behind every
  token.
- **A spoke** is an EVM chain: Base first, Ethereum next. A spoke holds the stablecoins
  that the payers deposit, and the tokens that stand for assets on the hub.

```text
             spoke (Base, Ethereum)                          hub (Bittensor)
 ┌───────────────────────────────────────────┐   ┌─────────────────────────────────────────┐
 │ payer ──deposit──► Vault (USDC, USDS)       │   │ pallet-tusd     tUSD, one per $ in vaults │
 │        ──sell────► CanonicalTao / Alpha /   │   │ pallet-liquidity-book   tUSD/TAO pool    │
 │                    Basket token             │   │ pallet-rails    orders, outbox, limits,   │
 │ Portal: numbers orders, emits OrderSent ────┼──►│                 markets, baskets, reserve │
 │         carries out the hub's answers ◄─────┼───│ pallet-subtensor stake, index hotkeys,    │
 │ RailsIsm: checks the validators' signatures │   │                  root baskets, credits    │
 │ Hyperlane Mailbox: delivers each message once│  │                                           │
 └───────────────────────────────────────────┘   └─────────────────────────────────────────┘
          ▲                    │ events                        ▲ attestations   │ signed messages
          │ Mailbox.process    ▼                               │ (Rails.attest) ▼ (RailsApi.relayable)
     ┌────┴─────────┐   ┌───────────────────────────────────────┴────────────────────┐
     │ relayer      │◄──│ Bittensor validator nodes: offchain worker with a brdg key  │
     │ (rrly key,   │   │ watches portals, attests orders and deliveries, signs the   │
     │  in a node)  │   │ hub's messages                                              │
     └──────────────┘   └─────────────────────────────────────────────────────────────┘
```

There is no bridge contract and no precompile on Bittensor. Nothing of the bridge runs in
Bittensor's EVM. Every value moves only by a dispatch of `pallet-rails`.

Every dollar takes one route:

```text
stablecoin ◄──► tUSD ◄──► TAO ◄──► subnet alpha ──► service credits
 (spoke)        (hub)     (hub)     (hub)            (hub, burned)
                            └──► validator basket (hub: TAO staked at one root validator)
```

TAO is bought only in the canonical pool. Alpha is reached only through TAO.

## 2. The parts

### 2.1 On the hub

| Part | Code | Role |
| --- | --- | --- |
| tUSD | `pallets/tusd` | A native balance, the dollar on Bittensor. Minted only when an approved bridge reports a deposit, burned only when it releases the stablecoin. Each bridge has a mint cap and a mint window. A bridge's route (chain, domain, portal) is fixed for ever. |
| Canonical pool | `pallets/liquidity-book` | The only tUSD/TAO market: Liquidity Book bins of 20 bp. It opens at the root oracle's price, limits each swap and each window, and keeps a TWAP. The protocol's liquidity is the vaults' interest, put into bins below the price. |
| Hub | `pallets/rails` | Takes orders in sequence, routes them in a storage layer, refunds on failure, queues answers, keeps the limits, markets, baskets, the TAO reserve and the token registry. |
| Router | `pallets/rails/src/router.rs` | One order's route: stablecoin → tUSD → pool → TAO → stake. |
| Limits | `pallets/rails/src/limits.rs` | Dollar bounds per chain, per message, per hour, per subnet and per basket. |
| Markets | `pallets/rails/src/markets.rs` | Opens and lists subnet alpha markets by rule (age, pool depth), at most `per_block` a block. |
| Validator baskets | `pallets/rails/src/validator_baskets.rs`, `baskets.rs` | One basket per root validator, opened by the hub on idle, named "beta <identity>". It follows hotkey swaps and takes sales only off root or when blocklisted. |
| TAO vault | `pallets/rails/src/tao.rs` | The stake behind sTAO (staked TAO, the bridge's canonical TAO token), and its harvest. Its hotkey earns root dividends like a root validator. |
| Totals | `pallets/rails/src/totals.rs` | Sends each token's backing and shares to the spokes in batches of up to 64. |
| Transport | `pallets/rails/src/transport.rs` | The outbox (`Rails.Outbox`, 1,024 places), Hyperlane message ids, the merkle tree, checkpoints. |
| Wire format | `pallets/rails/src/wire.rs` | ABI encoding of orders and answers. Golden vectors are shared with `Wire.sol`. |
| Bridge validator | `pallets/rails/src/offchain.rs` | The offchain worker: watches portals, attests, signs. |
| Runtime API | `pallets/rails/src/runtime_api.rs` (`RailsApi`), `pallets/liquidity-book/src/runtime_api.rs` | Quotes, `relayable`, `hub_identity`, `bridge_authorities`, limits, markets, baskets, receipts. |
| Staking hooks | `pallets/subtensor` (index hotkeys, `RailsDissolvedTao`, gamma) | Alpha stake for markets, root stake for baskets, credits at services. |

Runtime constants (`runtime/src/lib.rs`):

| Constant | Value |
| --- | --- |
| `RailsHubDomain` (the hub's Hyperlane domain) | 964 |
| `RailsMaxOutbox` | 1,024 |
| `RailsMaxAttestationsPerBlock` | 256 |
| `RailsReceiptsKept` | 100,000 |
| `RailsLimitPeriod` | 300 blocks |
| `LiquidityBookTwapPeriod` | 300 blocks |
| `LiquidityBookMaxBinsPerCall` | 64 |

Root is `EnsureRoot`. Pausing is `RailsPauseOrigin`: root or the guardian.

### 2.2 On each spoke (`contracts/evm/src`)

| Contract | Upgradeable | Role |
| --- | --- | --- |
| `Vault` | no | Takes deposits of the stablecoins it lists (USDC, USDS) and holds them as sUSDS through the PSM. Releases dollars only to the portal's order, inside a rate limit that only the owner moves. Pays in the coin that the order named, or the recipient's choice (`setPayoutToken`), or the default. `reportInterest()` sends the surplus to the hub. |
| `Portal` | UUPS | Numbers orders and emits `OrderSent`. Takes an order only while it holds an order slot. Checks its copy of the chain's limits under its own ceiling, and the AML oracles. Carries out each hub message once, in any order. Records a payment that the vault's allowance cannot cover as a debt (`owed`, `claim(to, coin)`). |
| `RailsIsm` | owned by the portal | Hyperlane message-id multisig ISM. Keeps every validator set with the nonce from which it applies. Only the hub's messages (kind 8) change the set. |
| `CanonicalTao`, `AlphaToken`, `BasketToken` (`IndexToken`) | no | Only the portal mints. Only a holder burns, through `sell`. Created with CREATE2, so the hub knows each address before the token exists. |
| `TokenDeployer` | library | The tokens' creation code, kept outside the portal's 24 KB. |
| `TokenRegistry` | library | The portal's handling of the messages that create and rename tokens, run on the portal's storage, kept outside its 24 KB. |
| `TimelockController` + Safe | — | Owns the portal and the vault. 48 h delay, a 2-of-3 Safe proposes and executes. |
| Hyperlane `Mailbox` | Hyperlane's | Delivers each message of the hub once. It is not ours: its address is read from the Hyperlane registry. |

Amounts: the hub and every canonical token count with 9 decimals, USDC has 6 and USDS
has 18. The vault counts deposits in 9-decimal dollars. What is below a billionth of a
dollar stays in the vault.

### 2.3 Off chain

| Part | Code | Role |
| --- | --- | --- |
| Relayer | `node/src/rails_relayer.rs`, flags `--rails-relayer <BRIDGE> --rails-relayer-rpc <URL> --rails-relayer-mailbox <ADDR>` | A part of the node, off by default. At each finalized block it reads `RailsApi.relayable`, checks `Mailbox.delivered`, estimates `process`, checks the gas and the fees against the operator's bounds, then signs with its own `rrly` key and sends. A second relayer backs off for 60 s after another one delivers. It decides nothing: a message is valid only with the signatures. |
| Swap page | `website/apps/bittensor-website`, route `/swap` | Reads the hub through its RPC and the spoke through the wallet. |
| btcli and SDK | `sdk/python` (`bridge`, `pool` commands), manifest `BT_RAILS_MANIFEST` | The same paths as the page, from a terminal. |
| Price feed (test only) | the test bench's operator scripts, outside this repository | Feed the root TAO/USD oracle on a test hub, where `//Alice` is the oracle. |

## 3. Trust and keys

| Key | Type | Where | What it can do | What it cannot do |
| --- | --- | --- | --- | --- |
| Bridge validator key | secp256k1, keystore type `brdg` | each validator node's keystore | With the threshold of others: attest orders and deliveries, sign the hub's messages | Alone: anything. Move funds outside the limits of the chain. |
| Relayer key | secp256k1, keystore type `rrly` | the relayer node's keystore | Pay gas for `Mailbox.process` | Forge or change a message. It loses at most the gas it holds. |
| Root | governance | Bittensor | Add bridges and validators, set limits, rules, caps, codes. Resume after a pause. | Open a portal above its ceiling. Release a vault above its allowance. |
| Guardian (hub) | an account named by `Rails.set_guardian` | Bittensor | Pause the hub, a bridge, the pool | Resume, or move anything. |
| Owner (spoke) | Safe 2-of-3 → timelock 48 h | spoke | Upgrade the portal, move the ceiling and the vault's allowance, take the surplus | Act faster than the timelock. |
| Pause guardian (spoke) | EOA | spoke | `pause()` on the portal and the vault | Resume. |
| Deployer | EOA | spoke | Nothing after the deployment | — |

What bounds a fault:

- A threshold of the validator set (recommended more than two thirds, as GRANDPA) must
  sign. Each change of the set is a new epoch, sent to every portal and signed by the
  set before it.
- **Limits of the chain**, on the hub: `escrow_cap`, `per_message`, `chain_hourly`,
  `netuid_hourly`, `basket_hourly`, `basket_cap`, `min_deposit`. A forged order, or a
  reorganisation of the spoke deeper than its confirmations, can move at most this much
  in an hour.
- **The portal's ceiling**, on the spoke, which only the timelock moves. Neither the hub
  nor a forged message opens the portal wider.
- **The vault's allowance**: a rate limit on releases.
- **Per-bridge mint cap** on tUSD: a compromised bridge mints at most its own cap and
  drains at most its own vault.

### 3.1 Threat model

What the bridge defends against, and what it trusts.

| Adversary | Can | Bounded by |
| --- | --- | --- |
| Fewer than the threshold of bridge validators | Withhold their votes and signatures | Liveness only: the rest still reach the threshold. A vote of a validator that left the set no longer counts. |
| The threshold of bridge validators | Forge orders into the hub and messages out of it | The limits of the chain on the hub, the portal's ceiling and the vault's allowance on the spoke, the per-bridge mint cap of tUSD. The ceiling and the allowance bound the stablecoin that the spoke pays out; they do not bound a forged mint of alpha, sTAO or basket tokens on the spoke. It is the trust root: choose the set as GRANDPA's. |
| A retired validator set | Sign any message for a nonce of its own epoch that is not delivered, with any body | Only a quorum of that set, and only for those nonces: a newer set signs from its first nonce, in order (`EpochOutOfOrder`). If keys of a set that left may be lost, the portal's owner retires it (`RailsIsm.retire`) and root has its messages signed by a later set (`Rails.retire_epochs`). A rotation is complete once every message of the old set is delivered. Root retires only after the change of the set is delivered (`SetChangePending`), and only upward (`AlreadyRetired`): the portal must know the heir before the hub has it sign. |
| A spoke reorganisation deeper than its confirmations | Undo a deposit the hub settled | The limits of the chain. Set confirmations to the chain's finality (64 blocks on Ethereum). |
| A hub fork | Get a validator to sign a block that does not stay | The worker signs only on the finalized block whose hash it checks. |
| A shared RPC provider | Feed every validator the same false logs | Validators should read different providers; a quorum on one provider trusts it. |
| A relayer | Delay, reorder, drop | Nothing else: it cannot forge or change a message; a second relayer takes over after a minute. |
| The Hyperlane Mailbox owner | Swap the default ISM or hooks; upgrade the Mailbox | The portal names its own ISM (`RailsIsm`), so a new default ISM does not apply to it. An upgraded Mailbox could call the portal without the ISM: the bridge trusts the Mailbox and its owner, bounded by the portal's ceiling and the vault's allowance. Verifying the signatures in the portal itself would remove that trust. |
| A spoke owner key | Upgrade the portal | The 48-hour timelock behind a Safe 2-of-3. On mainnet the owner and the guardian are different people. |
| A stablecoin issuer | Block or freeze an address | A blocked recipient is owed, not paid (`PaymentDeferred`); its slot and its limit come back. A frozen escrow needs a portal upgrade. |
| A listed address (AML oracle) | Receive what the hub pays it | Nothing is paid or minted to it: the portal keeps it in `frozen`. Only the owner releases it, to an account it names that is not listed, through its own timelock and `RELEASE_DELAY` (7 days) after `scheduleRelease`; the guardian can cancel in that time. |
| A validator set of another network | Sign a checkpoint of a testnet's hub that the spoke would take | The checkpoint names the hub's tree hook, which is bound to the hub's genesis (`hook_id`); each `RailsIsm` takes only its own hub's hook (`WrongHook`). Validators must still use keys of their own for each network. |
| A trader in the pool | Deposit dust far from the price, or in the block of a swap, to claim value or a larger cap | Far bins are valued at the lower of their price and the market's; a deposit in the block of a swap does not raise its caps; the pool keeps its existential deposit, and tUSD dust stays in the pool. |
| A gift of stake to an account of the hub | Move a share's value by stake that nobody bought | Staking refuses any stake that another coldkey sends to an account of the hub (`CannotUseSystemAccount`); the hub's vaults have no root hold and take no locked alpha. |
| A market registered again | Rules set for the netuid before the new market opens | Blocks and limits set while a netuid waits for its market are kept for that generation and move to the market when it opens. |
| Order spam | Hold the slots of a bridge, fill its queue | A minimum order on the portal, a deadline, and the slots that each answer brings back. On the hub an exit carries at least the chain's `min_deposit`, and a change of the validator set always has a place in the queue, so a full queue does not block removing a key. |
| A squatter of system accounts | Associate the TAO, index or basket hotkeys, name them as children | System hotkeys are refused as hotkeys of others; an index takes its hotkey back when it opens. |
| A quantum adversary | Recover a secp256k1 key from its public key | See 3.2: on the hub, a policy moves attestations to ML-DSA-65; on the spokes, the ISM is the next step. |

### 3.2 Path to post-quantum attestations

The hub knows each bridge validator by the Ethereum address of its secp256k1 key,
because the spokes verify secp256k1 (`RailsIsm`, OpenZeppelin `ECDSA`). The hub is
ready to take more:

- `AttestationProof`: `Secp256k1`, `MlDsa65 { validator, signature }`, or
  `Hybrid { secp, pq }`.
- `Rails.PqKeys`: the ML-DSA-65 public key of a validator, set by root with
  `set_pq_key`. A validator keeps its key while the policy asks for it; a validator
  without one cannot join then.
- `Rails.AttestationPolicyOf`: `SecpOnly` (default), `Hybrid`, `PqOnly`. Root moves it
  with `set_attestation_policy`, only when every validator has a key.
- `Rails.attest_with_proof(attestation, proof)` takes any proof the policy allows;
  `Rails.attest` stays the secp256k1 call. The post-quantum key signs the whole payload
  (`pq_attestation_message`), not its keccak hash, with the FIPS 204 context
  `bittensor/rails/attest/v1`.

The steps:

1. Validators register ML-DSA-65 keys while the policy is `SecpOnly`.
2. A signer that holds the ML-DSA-65 key submits `attest_with_proof` (the node's
   worker signs secp256k1 only, and stops under another policy).
3. Root sets `Hybrid`: a forger needs both schemes.
4. Root sets `PqOnly` once secp256k1 is no longer trusted.
5. On the spokes, the checkpoint signatures that the hub keeps (`Attestation::Signature`)
   stay secp256k1 until the ISM verifies a post-quantum scheme; a new attestation kind
   carries them then. That needs a portal upgrade through the timelock, not a hub change.

## 4. Into the hub: an order

```text
payer ─► Vault.deposit(token, amount, dest, minOut, deadline)   or   Token.sell(amount, dest, minOut, deadline)
           │ portal checks: order slot, limits copy, AML, dest ≠ 0
           ▼
      Portal emits OrderSent(nonce, payer, source, netuid, amount, dest, minOut, deadline)
           │ ChainConfirmations blocks (10 on Base; 64 recommended on Ethereum)
           ▼
      each bridge validator's offchain worker reads the log (its own RPC: rails/rpc/<chain id>)
           │ unsigned Rails.attest, signed by its brdg key
           ▼
      hub: threshold attested the same body for the bridge's next nonce?
           │ yes → route in a storage layer, count against the limits
           ├── success → Receipt(settled), queue the answer (if it pays on the spoke)
           └── failure → discard, Receipt(refunded), queue a refund of exactly what was taken
```

- Orders settle strictly in sequence per bridge. An order attested out of turn waits.
- A paused hub or a full queue keeps the attestations, and the hub settles the order on
  idle later.
- Destinations: `0` stablecoin (with a coin number, 0 = the recipient's choice), `1`
  canonical TAO, `2` alpha, `3` credits, `4` tUSD on Bittensor, `5` TAO on Bittensor,
  `6` basket, `7` interest (portal only).
- Credits, tUSD and TAO on Bittensor pay on the hub and send no answer.
- From Bittensor, `Rails.bridge_out(bridge, source, amount, destination, min_out)` pays
  TAO or tUSD and queues a payment to the spoke. It is the same route, run backwards.

## 5. Out of the hub: an answer

```text
hub queues a message in Rails.Outbox (Hyperlane v3: nonce, origin 964, hub sender, portal domain, portal, ABI body)
     │ block finalized by GRANDPA
     ▼
each validator signs the checkpoint (merkle root, index, message id) and attests the signature
     │ threshold reached → RailsApi.relayable(bridge) lists it with its metadata
     ▼
relayer: delivered? → estimate process → send Mailbox.process(metadata, message)   (gas from the rrly key)
     ▼
Mailbox → RailsIsm.verify (the set for that nonce) → Portal.handle → mint / release / record debt
     │ validators see the delivery and attest it
     ▼
hub deletes the message from the outbox
```

- A message is carried out once, in any order. A refused message (for example, the
  stablecoin blocks the address) is retried, and the messages behind it still go.
- **Order slots.** Every answer carries the bridge's order limit, a total that only
  rises. The portal takes order `n` only if `n < orderLimit`. The hub raises the limit
  only as far as its queue has room, so it never lacks room for an answer. When no
  answer is on its way, `Rails.grant_slots(bridge)` sends the limit alone (kind 3).
- If the relayers stop, the queue fills, the portal runs out of slots and takes no more
  orders. Payers keep their funds. The bridge resumes when delivery resumes.

Message kinds, in brief (full table: [`canonical-rails.md` §3.9](./canonical-rails.md)):

| Kind | Message |
| --- | --- |
| 1 | Payment or refund, with the order limit (and the coin for a stablecoin) |
| 2, 7 | Create an alpha or basket token |
| 3 | The order limit alone |
| 4, 5 | The chain's limits, or one subnet's rate |
| 8 | The validator set and threshold from the next nonce |
| 9 | Start the portal |
| 10 | Rename an alpha token |
| 11 | Totals of up to 64 tokens |
| 12 | The composition of a basket |
| 6 | Reserved for lock-and-mint, refused |

## 6. Finality

| Direction | Waits for | Bound if it is wrong |
| --- | --- | --- |
| Spoke → hub | `Rails.ChainConfirmations` blocks of the spoke (10 on Base) | The limits of the chain |
| Hub → spoke | GRANDPA finality of the block that queued the message | None needed: finalized blocks are not reverted |

## 7. Who pays

| Step | Payer |
| --- | --- |
| Deposit or sale on the spoke | the payer's own gas |
| Attestations and signatures on the hub | nobody: free unsigned transactions, priority `MAX/2`, at most 256 a block, only from registered keys |
| Delivery on the spoke | the relayer's `rrly` address, funded by the operator |
| Harvests (`harvest_tao`, `harvest_basket`) | whoever sends them |

The bridge takes no fee. A refund costs the relayer about as much as an attacker's
failed order costs the attacker.

## 8. Deployment topology

One **bridge** is one portal and its vault on one chain, with an id on the hub (`Tusd`
bridge id). Several bridges can share a chain: they share its limits. A new portal is a
new bridge, and the old one is retired with `Tusd.set_bridge_enabled(false)`.

| Role | Where | Settings |
| --- | --- | --- |
| Bridge validator | every Bittensor validator node in the set | `brdg` key in keystore; `--offchain-worker always`; spoke RPC in offchain storage under `rails/rpc/<chain id>` |
| Relayer | at least one node per bridge, a second for reliability | `--rails-relayer`, `--rails-relayer-rpc`, `--rails-relayer-mailbox`; optional bounds of one delivery: `--rails-relayer-max-gas`, `--rails-relayer-max-priority-fee`, `--rails-relayer-max-cost`; funded `rrly` address |
| Spoke contracts | each chain | `contracts/evm/script/DeploySpoke.s.sol`, env: `MAILBOX`, `HUB_DOMAIN`, `HUB`, `HOOK` (the third value of `RailsApi.hub_identity`), `VALIDATORS`, `THRESHOLD`, `EPOCH`, `OWNER`, `GUARDIAN`, stablecoins, `PSM`, `AML_ORACLES`, ceilings |
| Hub configuration | root | `Tusd.set_bridge`, `add_bridge_authority`, `set_bridge_threshold`, `set_chain_confirmations`, `set_bridge_mailbox`, `set_bridge_limits`, `set_alpha_token_code`, `set_basket_token_code`, `set_tao_cap`, `set_market_rules`, `set_basket_rules`, `set_bridge_enabled`, `start`. The sTAO address is registered from the deployment file; `start` sets the default 16 order slots and sends the first order limit. |

The steps in full are in [bridge operations](/docs/guides/bridge-operations) and
[bridge validators](/docs/guides/bridge-validators).

**Before Ethereum mainnet:**

- `Vault` speaks Spark PSM3 (`swapExactIn`, `swapExactOut`, `previewSwapExactIn`). PSM3
  exists on L2s, but on Ethereum mainnet USDC↔USDS goes through LitePSM and sUSDS is an
  ERC-4626. The vault needs an adapter there.
- Set the chain's confirmations to Ethereum's finality, not Base's 10 blocks.

## 9. Code map

| Concern | Files |
| --- | --- |
| Pallet entry points and storage | `pallets/rails/src/lib.rs`, `types.rs` |
| Order route | `pallets/rails/src/router.rs` |
| Outbox, merkle tree, checkpoints | `pallets/rails/src/transport.rs` |
| Encoding | `pallets/rails/src/wire.rs` ↔ `contracts/evm/src/Wire.sol` |
| Offchain worker | `pallets/rails/src/offchain.rs` |
| Relayer | `node/src/rails_relayer.rs`, node CLI in `node/src/cli.rs` |
| Spoke contracts | `contracts/evm/src/{Portal,Vault,RailsIsm,RateLimit}.sol`, `tokens/`, `transport/` |
| Deploy script | `contracts/evm/script/DeploySpoke.s.sol` |
| Runtime wiring | `runtime/src/lib.rs` (`pallet_rails::Config`, `RailsApi` impl), `runtime/src/proxy_filters/call_groups.rs` |
| SDK and btcli | `sdk/python/bittensor/rails.py`, `reads/rails.py`, `intents/rails.py`, `cli/commands/bridge.py`, `cli/commands/pool.py` |
| User docs | `docs/guides/rails.mdx`, `bridge-validators.mdx`, `bridge-operations.mdx` |
