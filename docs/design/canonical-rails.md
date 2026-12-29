---
title: Canonical rails
description: Design of the canonical cross-chain rails and the bridge between Base and Bittensor. A stablecoin on Base becomes tUSD, TAO, a subnet's alpha token, a validator basket or service credits on one route through Bittensor, and back.
---

# Canonical rails

This document is the design of the canonical rails as they are built in this repository.
It replaces `docs/canonical-rails-design.md` of the earlier demo (PR 3110).
[`canonical-bridge.md`](./canonical-bridge.md) is the map of the bridge's architecture: its parts, keys and message paths.
[`AUDIT.md`](https://github.com/RaoFoundation/subtensor/blob/main/AUDIT.md) lists the
trust assumptions, the admin powers, the invariants and the known risks.

## 1. Purpose

A person who holds USDC and an Ethereum wallet can use Bittensor without a Bittensor
wallet. That person can:

- get **canonical TAO**;
- get the **alpha token** of a subnet, for example `CHUTES` or `LIUM`;
- get the token of a **validator basket**: TAO staked at one root validator;
- buy **service credits** at a subnet's service, for example "USDC to LIUM credits";
- sell a token and get USDC back.

Every dollar takes one route. No other route exists.

```text
USDC  <->  tUSD  <->  TAO  <->  subnet alpha  ->  service credits
(spoke)   (hub)     (hub)      (hub)              (hub, burned)
                      ^
                      +---->  validator basket (hub: TAO staked on root)
```

A dollar reaches alpha only through TAO. TAO is bought only in the canonical pool, a
Liquidity Book pool of tUSD and TAO. There are no tUSD/alpha pools.

The payer needs USDC and the gas of its own transaction on the spoke. It pays nothing
else: the protocol pays to carry every message, in both directions. The payer can be a
wallet with a key or a contract wallet.

### In version 1

| Part | Where |
| --- | --- |
| tUSD, a native asset | `pallets/tusd` |
| The canonical tUSD/TAO pool (Liquidity Book) | `pallets/liquidity-book` |
| The hub: orders, vaults, reserve, registry | `pallets/rails` |
| The limits of a chain, in dollars | `pallets/rails/src/limits.rs` |
| Validator baskets | `pallets/rails/src/baskets.rs` |
| Index hotkeys, credits paid through a bridge, root staking for baskets | `pallets/subtensor` |
| The bridge validator, in the node's offchain worker | `pallets/rails/src/offchain.rs`, `pallets/rails/src/transport.rs` |
| The hub's runtime API for relayers and wallets | `pallets/rails/src/runtime_api.rs` (`RailsApi`) |
| Portal, vault, security module, tokens | `contracts/evm` |
| Deploying a spoke | `contracts/evm/script/DeploySpoke.s.sol` |
| The relayer, a module of the node (`--rails-relayer`) | `node/src/rails_relayer.rs`, [guide](/docs/guides/bridge-validators) |
| How the bridge is operated and funded | [guide](/docs/guides/bridge-operations) |
| Requests that a payer on another chain signs (`btauth/1-evm`) | `sdk/python/bittensor/http_auth_evm.py`, [guide](/docs/guides/signed-requests) |
| btcli `bridge` and `pool` | `sdk/python` |
| The swap page | `website/apps/bittensor-website`, route `/swap` |

### Not in version 1

- Lock-and-mint: a gamma token that users hold on another chain, and its unlock. The
  call, the kind of message and the place of the token are reserved, and each refuses
  (section 3.12).
- A pull model for services: a service that spends from a payer's deposit. Credits are
  spent when they are bought (section 3.5).
- `add_stake_for`: stake for an account on Bittensor from another chain. Section 9 says
  how the design leaves room for it.
- Migration of legacy wTAO.
- A second spoke. The design has many spokes. Only Base is deployed first, then Ethereum.

## 2. Words

- **Hub**: Bittensor. All value is settled here.
- **Spoke**: another chain, for example Base.
- **Transport**: how messages go between the chains. Orders reach the hub as
  attestations of the bridge validators. The hub's messages reach a spoke as Hyperlane
  messages, through Hyperlane's Mailbox on the spoke. There is no contract on Bittensor.
- **Security module** (ISM): the contract on a spoke that decides if a message of the hub
  is authentic: `RailsIsm`, a message-id multisig module of Hyperlane's kind whose set the
  hub's messages change.
- **Portal**: the contract on a spoke that sends orders and carries out the hub's answers.
- **Vault** (on a spoke): the contract that holds the stablecoins (USDC, USDS) as sUSDS.
  It cannot be upgraded.
- **Bridge**: one portal that the hub approved, with its own limits. A bridge has an id.
  Root chooses the id when it adds the bridge (`Tusd.set_bridge`); it is not the chain
  id. The test deployments of December 2026 are bridges 1 to 4 on Base Sepolia.
- **Order**: a message from a portal to the hub: "I took this, deliver that".
- **Answer**: a message from the hub to a portal: "pay this to that address".
- **Order slot**: the hub's promise to answer one order. The hub has set aside a place in
  its queue for that answer. A portal takes an order only if it holds a slot.
- **Order limit**: how the hub tells a portal its slots. The portal sends the orders
  whose number is below the limit. The limit is a total that only rises.
- **tUSD**: the dollar on Bittensor. One tUSD exists for each dollar of stablecoin that a
  vault holds.
- **Canonical TAO** (sTAO, "Staked TAO"): a token on a spoke for TAO staked on the hub's
  root. Its rate in TAO grows with the root dividends of the TAO hotkey. It is not wTAO,
  which the bridge does not handle.
- **Alpha token**: a token on a spoke. One token is one share of the hub's alpha stake on
  a subnet.
- **Alpha vault** (on the hub): the one keyless coldkey that holds the staked alpha of
  every subnet for all holders of the alpha tokens (`ALPHA_VAULT_ACCOUNT`). Its stake on
  each subnet is that subnet's vault.
- **Rate**: the alpha that one alpha token is worth. It grows. The number of tokens does
  not change.
- **Index hotkey**: a hotkey without a private key. It lends its stake to the best
  validators of its subnet by a fixed rule.
- **Credits**: gamma. One gamma is one dollar of a subnet's alpha, burned at a service.
- **Guardian**: an account that can pause, and can do nothing else.
- **Payer**: who paid for credits. For a payment through a bridge it is an address on
  the chain that it paid on: the chain id and the address together.
- **Limits of a chain**: bounds in dollars on what the bridges of one chain carry.
- **Bridge validator**: a validator node of Bittensor whose keystore holds a bridge key
  (secp256k1) that root registered. Its offchain worker attests the portals' orders to
  the hub and signs the hub's messages for the spokes.
- **Relayer**: a program that reads a signed message of the hub and delivers it to the
  spoke's Mailbox. Anyone can run one: it decides nothing. The operator runs the
  relayers and pays their gas.
- **Totals**: what stands behind the shares of a canonical token, all chains together:
  the stake and the number of shares. The hub sends them in batches.
- **Root**: the network of the validators that are paid a part of every subnet's
  emission. TAO staked there stays TAO, one for one.
- **Validator basket**: TAO staked on root at one validator, for the holders of the
  basket's token. One token is one share of it. The hub opens one for each root
  validator (section 3.11).

Where this document says USDC, read any stablecoin of the vault's list: USDC or USDS.
A payer pays in either, and a payment leaves in the coin that the order or the recipient
chose (section 3.7).

All amounts on the hub and all canonical tokens have 9 decimals. USDC has 6, USDS 18. The portal
converts. A part of a deposit that is smaller than one millionth of a dollar cannot
exist on the spoke, so no conversion loses value in that direction. In the other
direction, the part of an amount below one millionth of a dollar stays in the vault.

## 3. The parts

### 3.1 tUSD (`pallets/tusd`)

tUSD is a native balance. It is transferable. It is not an ERC-20 token on Bittensor's
EVM, and it does not leave Bittensor.

- tUSD is minted only when an approved bridge reports a deposit. It is burned only when
  that bridge releases the stablecoin. No extrinsic mints or burns.
- Each bridge has a **mint cap**: the most tUSD it can have outstanding.
- Each bridge has a **mint window**: a rate limit that refills linearly. An empty
  window is full again after its period.
- A bridge can burn only what it has outstanding. A bridge cannot release the
  stablecoin of another bridge.
- Root adds a bridge and sets its terms. A new bridge starts disabled. Root or the
  guardian disables a bridge. Only root enables it.
- The route of a bridge is set one time: its chain, its transport domain, its portal
  and its stablecoin. Root can change the mint cap and the mint window later, and
  nothing else. What a bridge has outstanding is in the vault of its portal, and what
  the hub still has to pay out for it is paid by that portal. Another portal could do
  neither. A portal is upgraded in place, at the same address. A new portal with a
  new vault is a new bridge, with a new id.
- An account holds zero or at least 0.01 tUSD.

Many bridges can mint tUSD. A bridge that is compromised can mint at most its own cap,
and can drain at most its own vault.

### 3.2 The canonical pool (`pallets/liquidity-book`)

The pool is the one place where tUSD and TAO trade. It runs Trader Joe's Liquidity Book
algorithm (LFJ v2). It replaced the constant-product `canonical-pool`; the test hub is a
new chain clone, so nothing migrates.

- **Bins.** Liquidity sits in bins of one price each. Bin `id` trades at
  `(1 + BinStep / 10,000) ^ (id - 2^23)` tUSD per TAO, computed in fixed point of 18
  decimals. The step is 20 basis points. The **active bin** holds the price. Bins above
  it hold TAO only, bins below it tUSD only, and the active bin may hold both. Inside a
  bin a swap has no slippage. A swap that empties the active bin of what it pays out
  moves on to the next bin with liquidity, at most 64 bins in one swap.
- **Shares of a bin.** A provider deposits into the bins of its choice
  (`LiquidityBook.add_liquidity(bins, expected_active, max_drift)`) and gets shares of
  each: TAO above the price, tUSD below it, and in the active bin as much of the bin's
  own mix as the deposit covers, so that a deposit cannot swap at the bin's price for
  free. One-sided liquidity is a range of bins on one side of the price. A share redeems
  its part of its bin at any time (`remove_liquidity`), also while the pool is disabled.
- **The fee.** As Liquidity Book's: a base fee of `base_factor * step` (0.3% by
  default) and a variable fee that grows with the square of the bins that the price
  crossed recently. The volatility accumulator forgets within a filter period of 3
  blocks, keeps half after it and nothing after a decay period of 50 blocks. The fee is
  at most 10%. It stays in the bins, for their providers. Root sets the parameters
  (`set_fee_parameters`).
- **Off at the start.** The pool ships disabled. Root enables it. Root or the guardian
  disables it. A disabled pool refuses swaps and deposits.
- **The first deposit opens the pool at the oracle's price.** The active bin is the bin
  of the root oracle's TAO price. Nobody opens the pool at a price of their choosing.
- **Limits that loosen with depth.** One swap pays in at most 2% of the value, at the
  active bin's price, of the reserve it buys from (the TAO for a swap of tUSD, the tUSD
  for a swap of TAO), within the bins that a swap reaches. All swaps in one direction pay
  in at most 20% of it in a window of 300 blocks that refills linearly. Liquidity on the
  side a swap pays into, and the swap's own input, raise neither limit. Root can change
  them.
- **No oracle in swaps.** As in Liquidity Book, only trades set the pool's price, and
  arbitrage brings it to the market's. No swap is refused for where the price stands
  against the oracle, or because the oracle is unavailable: a pool that needed the oracle
  to trade would halt with it. The limits above still hold. The oracle opens the pool
  (the first deposit), and the hub's dollar valuations read it (below). The former
  `set_oracle_guard` call (index 7) is removed; its index is not reused.
- **Time-weighted price.** The pool keeps a price accumulator of the active bin's price.
  `twap_price` is the average over at least 300 blocks (about one hour). It does not
  exist until the pool has that much history.
- **The protocol's liquidity.** The interest that a spoke's vault earns reaches the hub
  as an order of its portal (destination `TO_INTEREST`). The hub mints it as tUSD and
  spreads it over the 10 bins below the price, owned by the pool's protocol account
  (`add_protocol_tusd`, `protocol_account`): bids for TAO that no key can withdraw.

### 3.3 The hub (`pallets/rails`)

The hub settles orders. It holds no user balances between orders: the hub account is
empty before and after each order.

**Orders.** A portal emits each order as an event with its ABI body. The bridge
validators watch the portals in their nodes' offchain workers. Once a chain's
confirmations have passed (`Rails.ChainConfirmations`; 10 blocks on Base), each
validator attests the order to the hub in an unsigned transaction that its bridge key
signs (`Rails.attest`). When the threshold of validators attested the same body for the
bridge's next order, the hub:

1. takes the order only if its nonce is the next nonce of that bridge. Each order
   settles one time, in sequence. An order that the threshold attested out of turn
   waits, and settles as soon as those before it did.
2. runs the route in a storage layer. The route counts the order against the limits of
   the portal's chain (section 3.10). If a step fails, the hub discards all changes and
   queues an answer that returns to the payer exactly what the portal took.
3. writes a receipt: settled, refunded, rejected or skipped.

An order that the hub cannot take now, because it is paused or the bridge's queue is
full, keeps its attestations, and the hub settles it on idle once it can. What the payer
locked stays on the spoke meanwhile. The hub never lacks room for an order's answer: the
order is below the bridge's order limit, so it used an order slot, and the hub set aside
the place for the answer when it gave the slot (see "Order slots").

Nothing that happens to an answer on its way out can fail an order: an answer is a
message in a queue, which relayers deliver later.

**What an order can deliver.**

| Destination | What the hub does |
| --- | --- |
| Stablecoin | burns tUSD of the bridge, tells the vault to release dollars in the chosen coin |
| Canonical TAO | moves TAO to the reserve account, tells the portal to mint |
| Alpha token | stakes TAO in the subnet's vault, tells the portal to mint shares |
| Validator basket | stakes TAO on root at the basket's validators, tells the portal to mint shares |
| Credits | buys alpha, burns it, spends the gamma at the service for the payer, in the same dispatch. No answer |
| Interest (`TO_INTEREST`) | only from the bridge's own portal: mints tUSD into the protocol's liquidity in the pool (section 3.2). No answer |
| tUSD on Bittensor | transfers tUSD to an account |
| TAO on Bittensor | transfers TAO to an account |

**Refunds.** A refund returns the asset that the payer paid. A deposit returns
in the coin that was deposited. Burned tokens are minted back. A refund is whole: the hub takes nothing from
it.

**What cannot be paid is not settled.** An order for the zero address would settle on
the hub and then never pay out, because a token cannot be minted to that address. The
portal refuses such an order before it takes any funds. The hub refuses it too and
refunds the payer.

**The stablecoin is paid in whole units.** USDC has 6 decimals and the hub counts in 9.
The hub tells the vault to release whole units of the stablecoin, and the order's
minimum counts those units. The part of the tUSD below one unit is burned with the
rest, and its stablecoin stays in the vault.

**Minimum and deadline.** Each order carries `minOut` and `deadline`. If the route
would deliver less than `minOut`, or the hub sees the order after `deadline`, the hub
refunds it.

**The reserve.** One account holds the TAO behind all canonical TAO. The hub tracks the
supply of each spoke and never lets a spoke burn more than the hub let it mint. Each
spoke has a cap.

**The alpha vault and alpha tokens.** One keyless coldkey stakes the alpha of every
subnet with a market: `ALPHA_VAULT_ACCOUNT`, the first full hash of the domain
`subtensor/rails-alpha-coldkey/v1` that is neither an Ed25519 nor an Sr25519 public key.
No key of any scheme signs for it, so a quantum computer cannot take it. Only the hub
moves it. It owns every subnet's index hotkey and stakes there. Its stake on one subnet
is that subnet's vault. An alpha token is a share of it:

```text
shares minted = alpha staked * (shares + V) / (alpha in vault + V)
alpha paid    = shares burned * (alpha in vault + V) / (shares + V)
```

`V` is 0.001 of a unit of each. It is a guard against the first-depositor attack on
share vaults. Both divisions round against the trader. The staked alpha earns, and the
number of shares does not change. So one token is worth more alpha with time, as
wstETH is worth more stETH. The token does not rebase.

Each market has a cap on the alpha in its vault.

**A subnet that is dissolved.** The chain pays the stake of a dissolved subnet to its
stakers in TAO. The alpha vault receives that TAO, together with what other subnets
paid it. So the staking pallet records what it paid the vault for each subnet
(`RailsDissolvedTao`), and the hub moves that record into the market's pot
(`Rails.DissolvedPot`). From then on the alpha token can only be sold: each share gets
its part of that subnet's pot, and nothing of another's.

**A netuid registered again.** Markets have ids, and the spokes know a token by its
market's id (the `netuid` field of the messages). The first market of a netuid has the
netuid as its id. If the netuid is registered again for another subnet, the old market
keeps its id and its pot and only winds down; the new subnet gets a market with an id
of its own, counted down from 65,535 (`Rails.NextMarketId`), above every netuid. That
market has a new token on each spoke, at the CREATE2 address with its id as salt.
`Rails.MarketSubnet` maps such an id to its netuid, and `Rails.CurrentMarket` a netuid
to its latest market. The hub moves the old subnet's dissolution TAO into the old pot
when it opens the new market, so the pots never mix. `RailsApi.markets_of` gives each
token's market id and subnet.

**The outbox.** The hub cannot call a contract. It puts each message for a spoke in that
bridge's queue (`Rails.Outbox`), at most 1,024 messages. Each message is a Hyperlane
message: version 3, the bridge's nonce, the hub's domain, the hub as sender, the
portal's domain and the portal as recipient, and the ABI body (section 3.9). The hub
adds its id to a merkle tree, as Hyperlane's `MerkleTreeHook` does.

Once the block that queued a message is final (GRANDPA), each bridge validator of the
epoch that was in force then signs the message's checkpoint, as a Hyperlane validator
does, and attests the signature to the hub. A relayer reads the message with its
signatures (`RailsApi.relayable`) and calls `process` on the spoke's Mailbox. The
Mailbox asks the portal's security module, which checks the signatures against the set
that the portal knows for that nonce, and delivers each message once. When the
threshold of validators saw the delivery on the spoke, the hub deletes the message.

Orders and answers never share a transaction. A message that is not delivered holds no
order: it waits in its queue. A message that the portal refuses (for example a payment
to an address that the stablecoin blocks) is tried again by the relayers; the messages
behind it are delivered all the same, because the portal takes the hub's messages in
any order.

The spoke takes the hub's messages in any order. Each message is carried out one time.
A payment of an alpha token waits for the message that creates the token. A token keeps
the totals of the newest message that reported them.

**Order slots.** A spoke must not take a payer's funds for an order that the hub
cannot answer. So the portal takes an order only if it holds an order slot. A slot is
the hub's promise to answer one order: the hub has set aside a place in the bridge's
queue for that answer.

The hub does not send the portal a number of new slots. It sends an **order limit**:
the portal may send the orders whose number is below it.

- The hub keeps the limit of each bridge (`Rails.OrderLimit`). The slots that are out
  are the orders below the limit that the hub has not taken yet.
- Root sets how many slots can be out for a bridge at one time
  (`Rails.set_max_order_slots`); 16 until it does. It must be below the places of the
  queue, so that the hub can always queue a message of the limit. `Rails.start` sends
  the first limit with the start.
- The hub raises the limit when it queues a payment for the portal, by the slots that
  are missing, as far as the queue has places. The payment takes the limit along.
- The hub never lowers the limit. The portal keeps the highest limit that a message has
  brought (`Portal.orderLimit`). Without a slot, a deposit or a sale reverts with
  `NoOrderSlot`, and the payer keeps the funds.
- An order that pays out on Bittensor has no answer. The next payment to the portal
  brings the limit. When none is on its way, anyone calls `Rails.grant_slots(bridge)`:
  the hub sends the limit in a message of its own.

The limit is a total, so a message cannot lose a slot: the portal needs one of the
later messages to arrive, not each of them, and not in order. If the hub's messages are
not delivered, the queue fills, the portal runs out of slots and takes no more orders,
and the hub takes no more payments to that spoke: the bridge stops until the queue
drains. Its payers keep their funds.

**From Bittensor.** An account on Bittensor pays TAO or tUSD with `Rails.bridge_out`
and receives the stablecoin, canonical TAO or an alpha token on a spoke. The call
fails as a whole if it would deliver less than its minimum.

**Who pays for a message.** The hub pays nothing for its messages, and nobody pays the
hub for them. The bridge validators' attestations are free unsigned transactions; the
hub admits one only with a valid signature of a registered bridge key, one of each
validator for each message and kind, and at most 256 in a block. The operator's
relayers pay the gas of delivery on the spokes. A refund of a failed order is paid for
the same way: an attacker who makes orders fail spends the gas of each order on the
spoke, about what the relayer spends to deliver its refund (accepted on 2026-12-21).

**Totals.** A canonical token on a spoke knows only its holders' shares. The hub sends
each token's totals: the stake behind all shares, all chains together, and the number of
shares. The token derives what one share is worth (lazy accounting: no holder's balance
changes). The hub walks the alpha markets on idle, 16 netuids a block, and looks at the
baskets at the start of each walk. A token's totals are due once 361 blocks have passed
since they were last sent and what a share is worth has changed, or at once when it
changed by 1% or more; root sets both (`Rails.set_totals_policy`). The walk gathers what
is due and sends it at its end, in one message to each spoke that has the tokens: up to
64 tokens a message. Totals that a spoke with the token misses, because its queue has no
room, are not recorded as sent: they are due again once 361 blocks have passed, even if
what a share is worth has not changed since, and go to every spoke that has the token
again. Canonical TAO's totals change only at a harvest, and the harvest
sends them. A token keeps the totals of the newest message by its nonce, so an older
batch never overwrites a newer one. Totals are informational: every trade settles on the
hub at the hub's values.

**The composition of a basket.** When a basket is listed on a spoke, and whenever new
weights take effect at a rebalance, the hub sends the basket's validators with their
weights (kind 12). The portal emits it for explorers and does nothing else.

**The registry.** `Rails.Tokens` lists, for each bridge and asset, the address, the
name and the symbol of the canonical token. Wallets and integrators read it to tell
the canonical token from a copy. `btcli bridge tokens` shows it.

### 3.4 Index hotkeys (`pallets/subtensor/src/staking/index_hotkey.rs`)

The vault's alpha must be staked somewhere. If a person chose the validator, that
person would direct a large stake. So nobody chooses.

Each subnet with a market has an **index hotkey**: an account of the pallet, derived
from the netuid. It has no private key, so nobody can sign for it. It is not
registered and has no UID. Staking to it is ordinary staking.

The index hotkey lends all of its stake weight to children. A fixed rule picks them
from the last epoch of the subnet:

1. take the validators that have a validator permit and a dividend above zero;
2. order them by dividend, highest first, then by UID;
3. look at the first 32 at most. Keep a validator if its childkey take is not above
   the highest delegate take, and if it can accept one more parent;
4. stop at 8;
5. give each the same part, at most 25%.

With 4 children or more, all of the stake weight is lent. With fewer, each gets 25%
and the rest earns nothing until more validators qualify.

The rule runs again for one index per block at most, and for each index at most once
per childkey cooldown: the time an ordinary parent waits to change its children. The
children take effect at once, because the rule reads consensus results and no owner
chooses.

The rule runs in the idle part of a block. That step has two weights, each with
execution time and storage proof, and each with a benchmark: the step at its worst
(`refresh_index`), and the step when the index on turn is not due
(`index_refresh_scan`). The step reads nothing unless the block has room for the worst
case in both, and it reports the one that applies. At its worst the rule orders
65,535 validators, reads the list of parents of 32 candidates, and replaces 8
children. Each weight is the higher of two things (decision 41). The first is the
step's own bound, which the code states: its storage reads and writes by count, and a
storage proof of every value that it reads at its largest, with the trie path of each
read. The second is the weight of the benchmark. The reference machine has not
measured the two benchmarks yet. Until it has, a measured call that does more work
stands in for each, for the execution time: a registration for the refresh, and the
call that schedules children for the look. After the measurement the bound still
holds: a measured weight cannot take the step below it.

The bound holds in every state of the chain. Two of the values that the rule reads
have no limit in storage, so the bound does not take one from the chain's rules:

- **The results of the epoch.** They have one entry for each UID of the subnet. The
  rules let a subnet have 2,500 UIDs, but a number that was set before those rules
  can be higher: devnet has a subnet that allows 4,096. The count of a subnet's UIDs
  is a 16-bit number, so the bound and the benchmark use 65,535 entries.
- **The lists of parents.** A validator can have at most 100 parents, and no call
  makes a list longer. But a list that was stored before that limit can hold more,
  and it stays until its parents leave it. Testnet has 145 such lists, the longest
  with 129 entries (block 8,545,647). Mainnet has none: the longest of its 1,529
  lists has 61 entries (block 9,607,166). The rule reads the list of each candidate,
  so its weight must cover the longest list on the chain. The upgrade that brings
  index hotkeys starts a measurement of that list (`LongestParentKeys`). It reads
  the lists in the idle time of the blocks that follow, as many in a block as the
  block has room for. A new chain starts with no list, and its genesis says so. The
  weights cover a list of 256 entries (`MAX_LEGACY_PARENTS`). No index opens on a
  chain where the measured length is above that, or where the measurement is not
  finished (decision 44). No list above the limit grows, so the measured length
  stays true.

An index hotkey differs from an ordinary hotkey in four ways only:

- it can have 8 children, not 5;
- its take is 0 and cannot change, so its stakers keep all it earns;
- the protocol sets its children. No signature and no stake threshold applies;
- nobody can register it, swap to it, or make it a child.

All other validators keep the normal limits. What a child earns on the lent stake
flows back to the index hotkey's stakers, less the child's own childkey take.

Anyone can stake to an index hotkey with `add_stake`, as to any hotkey. The vault's
stake is its own position, counted by its coldkey.

### 3.5 Credits

A credits order runs USDC, tUSD, TAO, alpha, gamma, and then burns. It is one
dispatch on Bittensor (`Rails.execute`). In it the hub:

1. mints tUSD for the USDC that the portal locked, one for one;
2. buys TAO in the canonical pool;
3. buys alpha in the subnet's pool and burns it;
4. values the burned alpha in dollars, as a gamma mint does, and spends that gamma at
   the service for the payer.

Nothing rests between the steps: no gamma is in a deposit or in a balance at any
block. Nothing is left to hold or redeem. The service sees dollars of credit for the
payer. There is no pull model: no service takes from a deposit of the payer's, and no
spender of that kind exists.

If a step fails, the hub discards all of them and queues a refund. The portal then
releases the USDC to the payer. That is the case for a result below `minOut`, a
deadline that has passed, a limit of the chain, a pool or a subnet that is switched
off, and a service that is not listed. A hub that is paused takes no order and sends no
message, so it sends no refund either: the order waits with the transport and is
delivered again when root resumes. If its deadline has passed by then, it is refunded.

**The payer is a chain and an address.** The credit belongs to
`Payer::Evm { chain_id, address }`: the EIP-155 id of the chain that the payer paid
on, and the 20 bytes of its address there. The same address on another chain is
another payer. A contract wallet at an address on one chain says nothing about who
controls that address on another chain, so the bare address must never be a key. The
chain id is in the storage key and in the event. The text form is
`evm:<chain id>:0x<address in lower case>`.

The payer can be a contract. The portal checks no code and no `tx.origin`. A service
verifies a request of such a payer with ERC-1271 on the payer's chain, and with
EIP-6492 for a wallet that is not deployed yet. The scheme is `btauth/1-evm`: see
[signed requests](/docs/guides/signed-requests). The SDK has a reference verifier
(`bittensor.http_auth_evm`).

**Pricing that a pool cannot bend.** Three values price a credit. Each is conservative:

- the alpha is valued at the lower of the subnet's slow gamma price and its spot
  price. A buyer who pushes the spot price up gets no more credit;
- a TAO counts for no more dollars than the lower of the root oracle's price and the
  canonical pool's time-weighted price. A pool that is pushed cheap for a moment
  cannot turn one dollar into more than one dollar of credit;
- the order's `minOut` is in credits. If the buyer would get less, the order is
  refunded in USDC.

A credit is recorded in three places for the service to read:

- storage `SubtensorModule.GammaSpentByPayer(netuid, service, payer)`: a total that
  only grows;
- the event `GammaSpentV2`, with the payer, the origin chain and the order's nonce;
- the event `Rails.CreditsPurchased { bridge, nonce, payer, netuid, service, tao,
  alpha_burned, gamma }` of the hub. `payer` is the chain of the bridge and the address
  there that the order named. A supplier filters on its own service and credits that
  address.

A supplier must credit from finalized blocks, and can use the storage total to check
that it missed no event.

**Two events, and both stay.** A spend by a hotkey on Bittensor (`spend_gamma`) emits
`GammaSpent`, as before, and `GammaSpentV2` with the hotkey as the payer. It writes
both totals. `GammaSpent` is not retired: a service that reads it keeps working. A
spend through a bridge has a payer on another chain, which `GammaSpent` cannot name:
it emits `GammaSpentV2` only. A service credits a hotkey from one of the two events,
not from both. The burn of a registration or of a commitment is a spend by the hotkey at
the protocol's mining account (runtime 605): it too writes both totals and emits both
events.

### 3.6 The bridge validator (`pallets/rails/src/offchain.rs`)

There is no contract and no precompile of the rails on Bittensor. A validator node is a
bridge validator when its keystore holds a bridge key (key type `brdg`, secp256k1) whose
Ethereum address root registered (`Rails.add_bridge_authority`). After each block its
offchain worker, for each such key:

1. signs the checkpoint of every message of the hub that waits for its signature, once
   the block that queued the message is final;
2. reads the orders that each started bridge's portal emitted, up to the block that the
   chain's confirmations allow, and attests each that the hub waits for;
3. asks each bridge's Mailbox whether the messages that have their signatures were
   delivered, and attests each delivery.

Every attestation is an unsigned transaction of the hub (`Rails.attest`). The RPC
endpoint of each chain is the node's own setting, in the offchain database
(`rails/rpc/<chain id>`). A chain without one is not watched.

Root sets the validators and the threshold: any number from one to their number
(`add_bridge_authority`, `remove_bridge_authority`, `set_bridge_threshold`). Each change
is a new epoch, and goes to every portal as a message that the set before the change
signs (kind 8).

The runtime API (`RailsApi`) serves wallets and relayers: `relayable(bridge)` (the
messages with the threshold of signatures, ready for `Mailbox.process`), `quote` (what an
order would deliver now), `receipt`, `alpha_rate`, `baskets` and the other views. The
swap page and `ops/hub.mjs` read them.

### 3.7 Contracts (`contracts/evm`)

Nothing of the rails runs in Bittensor's EVM. **On each spoke:**

- `Vault` (not upgradeable). It takes the stablecoins of its list, in the order of its
  constructor (USDC, then USDS: an order numbers them from 1), and holds them as sUSDS,
  through Spark's PSM3. A payer deposits here (`deposit(token, amount, destination,
  minOut, deadline)`), so an approval of a stablecoin is only given to code that cannot
  change. `depositWithPermit` takes an EIP-2612 permit in place of an approval. The
  portal can do one thing at the vault: release dollars, inside a rate limit that only
  the owner changes. A payment leaves in the coin that the order named; an order that
  named none (coin 0) pays in the coin that its recipient chose (`setPayoutToken`), else
  in the first. If the PSM cannot pay that coin, the payment leaves in USDS. If the coin
  refuses the recipient (its issuer blocked it), the payment leaves in the coin that the
  recipient chose with `setPayoutToken`, and waits until it chooses one. On a chain
  without PSM3 (Ethereum mainnet) the vault needs an adapter. What the savings earn
  above what the portal owes is surplus: anyone sends it to the hub with
  `Vault.reportInterest()`, as an order of the portal itself to `TO_INTEREST`, less one
  dollar of margin and at most one message's limit. The portal then owes it to the hub,
  so it is not sent twice; a refund makes it surplus again. A report waits at least
  `interestCooldown` (one hour; the owner sets it) after the last one, so a hub that
  keeps refunding it costs the relayer one answer an hour at most.
- `Portal` (UUPS, upgradeable). It holds no stablecoin and no tokens, and it takes no
  approvals. It numbers the orders, sends them, and carries out the hub's answers.
  Each answer is carried out one time. It takes an order only while it holds an order
  slot: while its next order is below the highest order limit that the hub has sent
  (`orderLimit`, `orderSlots`). It keeps a copy of the limits of its chain and refuses
  a deposit that does not fit before the vault takes the USDC (section 3.10). It asks
  the AML oracles about each payer and recipient. A payer can be a contract: nothing
  asks for a key. The portal is close to the size limit of a contract (24,576 bytes):
  the optimizer runs 50 times.
- `RailsIsm` (owned by the portal). The portal's security module: it extends Hyperlane's
  `AbstractMessageIdMultisigIsm` (vendored from `@hyperlane-xyz/core` 12.4.0 in
  `contracts/evm/vendor/hyperlane`). It keeps every validator set with the nonce from
  which it applies, and checks a message against the set for its nonce. Only the
  portal adds a set, from the hub's message.
- `CanonicalTao`, `AlphaToken` and `BasketToken` (not upgradeable). Only the portal
  mints, when the hub says so. Only a holder burns, by calling `sell` on the token.
  The portal cannot take tokens from anyone. `AlphaToken` and `BasketToken` share
  their code (`IndexToken`): a token whose number stands still and whose worth grows.
  A portal puts its label before the name and the symbol of each token that it
  creates. The canonical deployment has no label. A test has one (decision 66).
- `TokenDeployer`, a library that the portal runs as its own code. It has the creation
  code of the tokens, which the portal has no room for: a contract's code is at most
  24,576 bytes.
- `TokenRegistry`, a library that the portal runs as its own code on its own storage:
  the handling of the hub's messages that create an alpha or a basket token and rename
  an alpha token. Its events and errors are the portal's. It leaves the portal about
  2 KB of room for later versions.
- `TimelockController` (OpenZeppelin). It owns the portal and the vault's settings.

**A payment of USDC can arrive in parts.** The vault releases a limited amount in a
period of time. This limit bounds what a fault can take. The portal records each
payment of USDC that the hub orders (`owed`) and releases what the limit allows at
that moment. The rest stays on record. Anyone can call `Portal.claim(address, coin)` later:
the vault then releases more to that address, as its allowance refills. The USDC goes
only to the address that is owed. The same holds while the vault is stopped: the debt
stays on record.

**No call fails in silence.** The portal never catches a failed call. If the
stablecoin refuses a payment, the whole transaction fails, and the relayer delivers the
hub's message again later. A
contract that caught such a failure would succeed with too little gas. A relayer that
estimates gas would then send transactions that do only half the work, and a caller
could choose the gas so that a step fails. Where a step can wait without a fault, the
contracts decide that in code: a payment above the vault's allowance leaves a debt on record.

**Token names.** When root lists a market, the hub reads the subnet's identity from
the chain and sends the name and the symbol to the portal. The symbol is the first run
of letters and digits of the name, in upper case, at most 11 characters: "Chutes"
gives `CHUTES`, "lium.io" gives `LIUM`. A subnet without a usable name is `SN64`. The portal creates the token
with CREATE2, with the netuid as the salt and with creation code that takes no
arguments. So the address of a subnet's token is known before the token exists, and
the hub's registry can list it. A name is fixed when the token is created.

**What the alpha token shows.** `rate` is the rate that the hub reported with the last
mint. `principalOf(holder)` is the alpha that the holder's tokens were worth when the
holder got them. The swap page reads the live rate from the hub and shows, in its
list of tokens, "worth X alpha, +Y% since bought". A basket token shows the same, in
TAO.

### 3.8 The transport

**Into the hub.** No relayer and no storage off the chain take part: the bridge
validators read the portals' events and attest them (section 3.6). The hub settles an
order when the threshold attested the same body.

**Out of the hub.** Hyperlane's message format, Mailbox and multisig security module on
the spoke; on the hub, the queue, the merkle tree and the signatures are the pallet's
own storage (section 3.3). The relayer is a part of the node (`node/src/rails_relayer.rs`,
`--rails-relayer`), with its own `rrly` key: it reads
`RailsApi.relayable` and calls `Mailbox.process` with the metadata of a message-id
multisig module (the merkle tree hook's address, the root, the index and the
signatures). Anyone can relay: a message is valid only with the signatures.

**Finality.** The two directions differ.

- Bittensor to a spoke: a validator signs a message only at a block that GRANDPA has
  finalized. A finalized block is not reverted.
- A spoke to Bittensor: a validator does not wait for Ethereum to finalize the block of
  Base. It waits for the chain's confirmations (10 blocks of Base, about 20 seconds),
  which root sets per chain (`Rails.set_chain_confirmations`). If Base reorganised
  deeper than that, the hub would have settled an order whose deposit is gone. The
  limits of the chain bound that loss (section 3.10).

**The threshold.** A message needs the signatures of the threshold of the set. Root
sets it; with `n` validators, more than two thirds (`3m > 2n`) is the recommended value.

The rails depend on no more than this from the transport:

- the hub takes orders strictly in sequence, so an attestation out of turn waits;
- the portal carries out each message of the hub one time, by its nonce, in any order;
- the Mailbox delivers each message one time.

### 3.9 The wire format

Both directions use the Solidity ABI encoding, except the lists of messages 11 and 12,
which are packed big-endian after their ABI head. The contracts never read SCALE.
`pallets/rails/src/wire.rs` is the only code that converts, and `contracts/evm/src/Wire.sol`
reads it. An order is 12 words and has exactly one valid encoding: a field that its
kind does not use must be zero. The first word is a version. The Rust and the Solidity
tests share golden vectors.

| Kind | Message of the hub | Words |
| --- | --- | --- |
| 1 | A payment or a refund. It carries the order limit of its bridge and, for a stablecoin, the coin to pay in | 12 |
| 2 | Create the alpha token of a subnet | 6 and two strings |
| 3 | The order limit alone | 3 |
| 4 | The limits of the portal's chain, with a version that only rises | 9 |
| 5 | The hourly rate of one subnet on the chain | 6 |
| 6 | Reserved for lock-and-mint. The hub sends none, and a portal refuses it | 5 |
| 7 | Create the token of a validator basket | 6 and two strings |
| 8 | The validator set and the threshold from the next nonce on | 5 and the addresses |
| 9 | Start the portal | 2 |
| 10 | The new name of a subnet's alpha token | 4 and a string |
| 11 | Totals of up to 64 tokens: two words (kind, nonce), then each token packed in 19 bytes: asset (1), netuid or basket (2), stake (8), shares (8) | 2 words + 19 bytes a token |
| 12 | The composition of a basket: three words (kind, nonce, basket), then each validator packed in 36 bytes: hotkey (32), weight in millionths (4) | 3 words + 36 bytes a validator |

An asset is `0` the stablecoin, `1` canonical TAO, `2` an alpha token with its netuid,
`3` a basket token with the basket's id. A destination is `0` to `2` those tokens, `3`
credits, `4` tUSD and `5` TAO at an account on Bittensor, `6` a basket token, and `7`
interest, which only a portal sends for its vault (`Wire.check` refuses it from a
payer).

### 3.10 The limits of a chain (`pallets/rails/src/limits.rs`)

A bridge that is compromised must not be able to move more than a bounded amount in a
bounded time. So each chain has limits in dollars, and the hub applies them to every
message. They are on the hub because the hub is where value is created: a portal's own
check protects the payer from a refund, and is not what bounds a loss.

| Limit (`ChainLimits`) | First value | What it bounds |
| --- | --- | --- |
| `escrow_cap` | 50,000 dollars | The stablecoin that the chain's portals hold for the hub |
| `per_message` | 2,000 dollars | One deposit, one sale, one payment from Bittensor |
| `chain_hourly` | 5,000 dollars | All messages of the chain's bridges in one hour, for each direction. Round trips through tUSD net against each other, and every message counts in full against three times this rate |
| `netuid_hourly` | 2,000 dollars | The messages that name one subnet in one hour, for each direction. Root can give one subnet its own rate |
| `min_deposit` | 5 dollars | The least of one deposit. The protocol pays to carry it |
| `basket_hourly` | 2,000 dollars | The messages that name one validator basket in one hour, for each direction |
| `basket_cap` | 25,000 dollars | What the tokens of one basket on the chain are worth |

- **Who sets them.** Root only: `Rails.set_bridge_limits(chain, limits)`, with the
  event `BridgeLimitsSet`, and `Rails.set_bridge_netuid_limit` for one subnet. A chain
  has the first values until root sets others.
- **How the hub counts.** In dollars with 9 decimals: the stablecoin and tUSD at their
  face, and TAO at the higher of the pool's time-weighted price and the oracle's
  price. An order counts on the way in. If the hub pays on the spoke for it, it also
  counts on the way out. A payment from Bittensor counts on the way out. The pool can
  sell TAO above both prices. So a sale of TAO, an alpha token or a basket's token for
  the stablecoin counts on the way out at the tUSD that is burned for the payout, if
  that is more. A refund counts as nothing: it returns what an order brought.
- **A round trip through tUSD nets.** A deposit of the stablecoin for tUSD on
  Bittensor and an exit of tUSD to the stablecoin are the two legs of a round trip.
  Each leg first takes back what legs of the other kind counted in the chain's window
  of the other direction, at most its own dollars, and counts only the rest in its own
  window (`Pallet::count_netted`, `Rails.RoundTripWindows`). So one payer who deposits
  and exits the same dollars again and again cannot shut the windows to everyone else
  (audit 2026-12-28, M-1). A leg nets only against the other leg: what a sale of
  canonical TAO, an alpha token or a basket's token, or a payment of one, uses of a
  window counts gross, and no leg takes it back (audit 2026-12-28 round 2, M-2).
  Netting never takes a window below nothing, and the limit of one message holds for
  the whole leg. What a deposit mints is bounded on its own by the bridge's tUSD mint
  window, which netting does not touch. Every other route counts as above.
- **The gross windows.** Every message also counts at its full amount, netted or not,
  in the chain's gross window of its direction (`Rails.GrossWindows`), which admits
  three times the chain's hourly rate (`limits::GROSS_HOURLY_FACTOR`; 15,000 dollars an
  hour at the start) and which netting never lowers. So round trips that net to
  nothing still move at most three times the hourly rate in an hour: also when the
  deposits were forged by the bridge's signers, the chain pays out at most that much
  of the stablecoin in an hour. A payer who goes round at the full hourly rate can do
  it three times an hour without shutting out anyone. The factor is a constant of the
  hub; the portals' copy of the limits (`ChainLimits`) does not carry it.
  `RailsApi.bridge_limit_available` for the chain reports the lesser of what its
  window and its gross window admit: what a message that does not net fits.
- **The fee of a round trip.** Each leg of a round trip through tUSD pays the fee of
  its chain (`Rails.TusdFee`, 10 basis points by default, `Rails.set_tusd_fee`), rounded
  up, in tUSD to the treasury of the rails (`Pallet::treasury_account`, a keyless
  account of the hub; root pays out of it with `Rails.pay_treasury`). The windows count
  what the leg brought; the recipient gets the rest, and the quotes (`RailsApi.
  quote_order`, `quote_bridge_out`) say what is left. An empty treasury cannot hold less
  than 0.01 tUSD, so a fee below that to an empty treasury is not taken. The fee stays
  tUSD, which the portal's vault still backs. The portal's own copy of the deposit
  window does not net: it counts deposits only, and exits do not give back to it.
- **A window.** An hourly rate is a window that refills linearly (`RateWindow`): what
  a message uses of it comes back evenly over one hour. When root changes a rate, a
  window keeps what it has admitted and gives it back at the slower of the two rates
  until its next message. So a lower rate holds from the block that sets it. When the
  hub refunds a deposit, the portal's copy gives back only what its window may still
  count of it: the time since its last use refills at the slower rate, the time before
  at the highest rate the window held since it was last empty, and a deposit from
  before the window was last empty gives back nothing (`RateLimit.restoreUnder`). So
  the portal is never looser than the hub, which never counted the deposit.
- **What a message that does not fit does.** An order is refunded in full. A payment
  from Bittensor fails, and nothing moves.
- **The portal's copy.** `set_bridge_limits` also queues a message for each portal of
  the chain (kind 4). The portal keeps the newest by its version and refuses a deposit
  that does not fit before the vault takes the USDC. The portal applies no limit above
  its own **ceiling**, which only its owner moves, through the timelock. So neither
  the hub nor a forged message can open the portal wider than the multisig decided.
  The hub applies the cap of a basket alone: a portal cannot value a basket's shares.
  The hub also counts credits alone under a subnet's rate: credits name the subnet
  that lives at a netuid now, and the hub counts them under that subnet's market
  (`market_of`), whose id the portal does not know. The portal counts a deposit for
  credits under the chain's rate only, and the hub refunds one that its market's
  window does not admit.
- **The escrow.** The hub counts what each chain's portals hold for it
  (`RailsApi.chain_escrow`). The portal counts what was locked and not yet paid out,
  and pays out no more than that.

### 3.11 Validator baskets (`pallets/rails/src/baskets.rs`)

A basket is the product for a holder who wants what a root staker earns.

**What it holds.** An account that stakes TAO at a root validator keeps its TAO one
for one: root has no pool. What the stake earns is a part of the validator's fund of
subnet alpha, which the validator's root dividends build. A claim sells that part for
TAO and stakes it. A basket holds such stake at one validator: the hub opens one basket
for each root validator. The code still takes up to 8 validators, for the baskets that
root opened before runtime 606. Its account has no key and takes nothing.

Child keys do not exist on root. So a basket cannot lend its stake through an index
hotkey, as the vault of a subnet does. Its keyless account stakes at each validator
directly, and that account does the work of the index hotkey, by a rule that nobody
signs for, with no take.

**Why the basket does not call `stake_into_basket`.** The chain has that call and
`swap_basket`. `stake_into_basket` buys a copy of what a validator's fund holds: up to
256 subnet positions, with one swap for each. An order across 8 validators could not
settle in one bounded step. The positions that it buys earn no root dividends, and no
call pays a part of them out. `swap_basket` is the validator's own trade, signed by
the validator's coldkey. A basket of the rails holds what a root staker holds, and
claims with the chain's own claim (`claim_root_with_hotkey`), as its keyless account.

| Step | What the hub does |
| --- | --- |
| A purchase | Stakes the TAO at the basket's validator, within the basket's cap. Mints shares. A basket of several validators (opened before runtime 606) takes no purchase |
| A sale | Burns the shares. Pays from what is idle in the basket's account first. Unstakes the rest from every validator in proportion to the stake there. Pays TAO, tUSD or the stablecoin, with the order's minimum |
| A harvest (`Rails.harvest_basket`, anyone) | Claims what the stake earned at one validator. The claim stakes it there. At a validator of the list it brings at least 0.1 TAO, or it changes nothing. At a validator that is not in the list, the hub unstakes it to the basket's account |
| A rebalance (`Rails.rebalance_basket`, anyone, once in a basket period) | Stakes what is idle. In a basket of several validators, also moves stake from those above their weight to those below |

**What a basket trades for.** A basket is bought with the stablecoin or with TAO. It
is sold for the stablecoin, TAO or tUSD. The hub takes no order that trades a basket
for an alpha token, for credits or for another basket, and none that pays for a basket
with an alpha token. Such an order would unstake at up to 8 validators and then stake
or spend again, and no benchmark measures that. A holder sells for TAO and buys with
it: two orders. The portal refuses such an order before it burns a token
(`NoSuchRoute`), and the hub refunds one that arrives all the same (`InvalidRoute`).

A paused hub harvests and rebalances no basket.

**The index.** A share is worth what the basket holds divided by its shares, with the
virtual shares of every vault of the rails. The number of shares stands still, so a
share is worth more TAO over time. The token does not rebase.

**Yield enters the index over one basket period.** Yield reaches the stake only when
someone harvests it. If the index rose at a harvest at once, a buyer could come just
before a harvest and leave just after, with a part of what the earlier holders earned.
So what a harvest adds is locked, and enters the index evenly over one basket period:
one day.

**A harvest has a least.** What root stake earns at a validator is a part of the
validator's fund: subnet alpha in up to 256 positions. A claim of the staking pallet
sells the claimant's part of each position for TAO. It does not sell a part that is
too small: one that is worth less than 0.0001 TAO, or a part of a position that is
itself small. The claim still uses up all that the claimant earned, so those parts
stay in the fund, for the validator's other stakers. A small claim is mostly such
parts. A staker chooses when to claim. The holders of a basket cannot: anyone can
send a harvest. So a harvest at a validator of the list fails with `HarvestTooSmall`,
and changes nothing, if its claim would use up what the basket earned there and bring
less than `MinHarvest`: 0.1 TAO. The staking pallet says whether it carried a claim
out. It carries none out that is below its own least: such a claim uses up nothing,
and the harvest succeeds with nothing.

The TAO vault has the same least (`Rails.harvest_tao`): anyone can stake at its hotkey
too, and would get the parts that a small harvest leaves. On idle the hub tries a harvest
that is too small again after one harvest period. If the vault has nothing staked, it
earns no more, and what it earned before is claimed at any size.

The numbers are from a copy of mainnet's state of 2 December 2026, at the nine
validators with the most stake on root. Each fund had about 130 positions.

| The basket earned, and claims | Part that stays in the validator's fund |
| --- | --- |
| 0.005 TAO | 8% to 55% |
| 0.02 TAO | 6% to 22% |
| 0.05 TAO | 4% to 7% |
| 0.1 TAO | 0.2% to 2.4% |
| 1 TAO | 0% to 1.6% |

**A harvest costs its caller a claim.** On the same state, a harvest at each of the
eight largest validators declared 0.54 to 0.69 seconds of block time and was charged
0.16 to 0.21 seconds: 0.04 to 0.05 TAO. It was charged that also when it brought
nothing. The cost follows the size of the validator's fund, not what the basket
earned. Three such harvests fit in one extrinsic. Nobody is paid to harvest, so the
a program of the operator does it, when a claim is worth its fee. The staking pallet says what
a claim would bring (`BetaBasketRuntimeApi.get_basket_claim_preview`, with the
basket's account).

**The hub measures; it does not trust.** A stake or an unstake on the chain is not
exact. Staking keeps the existential deposit in the account that pays, once. An
unstake that leaves less than the smallest nomination at a validator pays that rest
out too (0.02 TAO on mainnet). So the hub reads what the basket holds before and after
each step and counts the difference. What the basket holds is the stake at its
validators and the TAO in its account above the existential deposit. A sale is paid
exactly what its shares are worth. What an unstake frees beyond that stays in the
basket's account, counts for the shares, pays the next sale first, and is staked at
the next rebalance. A gift of stake or of TAO to the basket's account raises the
index: it is a gift to the holders.

**A basket whose stake moved takes no order.** Stake on root does not move by itself.
But a validator that swaps its hotkey takes all stake to the new hotkey. Until the
basket names that hotkey, its shares would be priced without that stake: a buyer would
get them too cheap. The hub keeps what it left staked (`booked`). If the validators
hold less, the basket takes no order, harvest or rebalance (`BasketImpaired`), and
orders are refunded. The hub's walk of root's uids follows the swap: it finds the new
hotkey at the validator's uid with the basket's stake at it, and the basket continues
there. Then the basket trades again, and a share is worth what it was. Nothing else
outside the hub unstakes a basket: when root raises the smallest nomination, the
staking pallet sweeps the nominations below it, but not those of an account of the hub
(`clear_small_nominations`).

The staking pallet keeps the stake at a validator in shares, so a position can read a
few rao lower after other accounts staked or unstaked there. That must not stop a
basket. So the check allows a shortfall of one part in 10,000 of what the hub left
staked. Rounding moves single rao, and a hotkey swap moves all that the basket has at
the validator.

**Which baskets.** The baskets of the rails are Bittensor's own root-validator
baskets. The hub walks root's uids on idle, a few a block, and opens a basket for each
root validator that has none: all of its stake at that validator, named "beta" and the
validator's on-chain identity, with a symbol of "beta" and up to six capitals of that
name. Root can keep a validator out (`Rails.set_basket_blocked`) and sets the cap of new
baskets and how many the hub lists in a block (`Rails.set_basket_rules`). The hub lists
each basket on every started bridge at the address where the portal creates its token,
from the portal's basket token code (`Rails.set_basket_token_code`). A basket takes
purchases while its validator is on root and not kept out; otherwise it takes sales
only. A validator that swaps its hotkey keeps its uid: the walk finds the new hotkey
there with the basket's stake at it, and the basket follows. A token's name is fixed
when the basket opens, as the portal renames only alpha tokens.

**Weights and caps.** Each validator of a basket has a weight, and two caps: the
largest part of the basket's stake that may be there, and the most TAO. A basket that
the hub opens has one validator, with all the weight and no cap below the basket's own.
The code takes up to eight: a basket that root opened at several validators before
runtime 606 keeps its list and takes sales only. A validator of weight zero is on its
way out: a rebalance moves its stake to the others, and it leaves the list when it
holds nothing.

**The rebalance.** At most once in a basket period, by anyone. It fails as a whole if
it would lose more than 0.5% of what it moves. On root a move loses nothing. The limit
holds if that ever changes.

**A validator that left can still be harvested.** A validator leaves the list when its
stake is gone. The basket can have earned there since the last harvest. So a harvest
takes any validator, not only one of the list. The claim is the same, and it stakes
what it realizes at that validator. Stake outside the list does not count for the
shares. So after a claim at a validator that is not in the list, the hub unstakes all
that the basket has there, in the same step. It is then in the basket's account: it
counts, it pays the next sale, and the next rebalance stakes it. A harvest at an
account where the basket has nothing changes nothing, and its caller pays for it.

**The list of hotkeys of a vault, and the weight.** The staking pallet keeps, for each
account, the list of the hotkeys that it stakes at. Each unstake reads the stake at
every hotkey of that list: 14 reads for each. A sale of an alpha token unstakes once.
A sale of a basket unstakes at up to 8 validators, and a rebalance up to 22 times. So
the length of the list of a vault is a part of the weight of those calls.

- **No other account can make the list longer.** An account that has a key can refuse
  stake that others send to it at a new hotkey. An account of the hub has no key. So
  the staking pallet refuses for it. It treats the accounts of the hub as it treats
  every account of the protocol (`is_system_account`): the accounts that a pallet
  derives, by their first bytes, and the two vaults and the TAO hotkey of the hub by
  name. It takes no transfer of stake to such an account, at any hotkey: a gift would
  be a position that the hub does not count. And it takes no swap of a coldkey into
  such an account: a swap would hand over hotkeys and subnets, and what those earn is
  staked for their owner with no check. The accounts of the tUSD/TAO pool are the
  protocol's too: a swap moves the source's tUSD and pool shares, and nobody could take
  them out of the pool's own accounts.
- **The weight counts the list as it is.** The benchmarks measure a vault that stakes
  only where the hub put its stake for them. The list can be longer. A validator that
  left a basket can stay in it: the staking pallet keeps a hotkey while a rounding
  rest of a claim is owed there. And someone can have sent stake to a future vault
  before the runtime had the rule above. So `Rails.execute`, `Rails.rebalance_basket`
  and `Rails.harvest_basket` add, for each unstake that they can do, the reads of the
  whole list (`unstake_walks`, `rebalance_weight`, `sweep_weight_bound`). An unstake of a
  basket's account counts twice: the account is a nominator, and an unstake that
  leaves less than the smallest nomination unstakes that rest too. A call in a batch
  is weighed before the batch runs, and the calls before it can make the list longer.
  So a rebalance declares 16 hotkeys more than the list has when it is weighed: a
  purchase before it and the rebalance itself can each add eight. A harvest declares
  its one unstake for the longest list that the account can come to have. Both are
  charged for what they did, with the list as it was then. All of this counts again
  what the benchmarks read of their own list: too much by a few reads, never too
  little.
- **The list of a basket's account has 64 hotkeys at most.** Every other coldkey has
  256, and can take its stake from a hotkey to make room. The account of a basket
  cannot. The bound has a second purpose. A call that declares more weight than one
  extrinsic may have never enters a block: 2.60 seconds of execution on this
  runtime. A harvest declares the claim of the staking pallet, which is up to 2.48
  seconds for the largest fund that one claim handles, and its own unstake on top.
  With a list of 256 hotkeys that unstake would not fit, and a rebalance, with its
  22 unstakes, would not fit from about 150 hotkeys on. With 64, a harvest declares
  2.53 seconds at most, and a rebalance 1.06 seconds. A test on the production
  runtime holds both to the limit. The vault of a subnet keeps the 256 of every
  coldkey: it unstakes once in a sale, and it stakes at one hotkey.
- **A basket opens only at an account that stakes nowhere** (`BasketAccountInUse`). If
  someone sent stake to the account of a basket's number before the rule, root opens
  the basket under another number. A subnet has one vault, so the hub does not refuse
  it: the weight covers its list. A list that is full, with 256 hotkeys, is the
  exception: the vault then cannot stake at its index hotkey, and only a migration
  helps (section 11).

A basket stakes at 8 validators at most at a time, so its account has room for 56
that left and stayed in the list. After that, a list that names a new validator does
not come into force: the rebalance that would stake there fails as a whole, and the
basket goes on with the list that it has. Root then opens a new basket.

**Caps of the product.** Each basket has a cap in TAO (`Rails.set_basket_cap`). Each
chain has an hourly rate for each basket and a cap on what the chain has outstanding
of one basket, in the limits of the chain (`set_bridge_limits`).

**The hold on root stake.** The chain can make root stake wait before it leaves
(`RootStakeUnlockInterval`). It is zero on mainnet now. If governance sets it, a sale
or a rebalance fails while the stake at a validator is inside the hold, and the order
is refunded. Anyone can then keep a basket's stake inside the hold with small gifts of
stake. A basket needs an exemption or a queue of unstakes before that value is set.

### 3.12 Reserved for lock-and-mint

Lock-and-mint would let a holder lock gamma on Bittensor and hold a wrapped gamma
token on another chain. It is not built. Three places are reserved, so that a later
version adds it without moving anything:

- the call `Rails.bridge_lock_gamma`, at call index 20. It fails with
  `LockAndMintDisabled`;
- the message kind 6 (`MintGamma`). The hub sends none, and a portal refuses it;
- the place of the wrapped gamma tokens in the portal (`wrappedGamma`), which nothing
  sets, and `BridgeEscrow` on the hub, which holds nothing.

The shape of that token and its unlock are not decided.

## 4. Flows

### Buy an alpha token

1. The payer approves the vault for a stablecoin of its list (USDC or USDS), one time.
2. The payer calls `Vault.deposit(token, amount, destination, minOut, deadline)`. The
   vault takes the coin, turns it into sUSDS and tells the portal the dollars.
3. The portal uses an order slot and emits order `n`: `n` is below its order limit.
   Without a slot the whole call reverts, and the payer keeps the USDC.
4. After the chain's confirmations (10 blocks of Base), the bridge validators attest the
   order to the hub. With the
   threshold of attestations, the hub takes it.
5. The hub mints tUSD, swaps it for TAO in the canonical pool, stakes the TAO from the
   alpha vault at the subnet's index hotkey, counts the new shares, and queues the
   answer.
6. Once the block is final, the validators sign the answer. A relayer reads it with
   its signatures and calls `process` on Base's Mailbox.
7. The portal mints the alpha token to the payer. The answer says an order limit that
   is one higher, so the portal has a slot again.

On the local rig this takes about 10 seconds.

### Sell an alpha token

1. The holder calls `sell` on the token. The token burns and the portal sends the
   order.
2. The hub unstakes the alpha of the shares, swaps TAO for tUSD, burns the tUSD, and
   answers.
3. The vault releases the stablecoin that the order named, or that the holder chose
   (`setPayoutToken`), to the holder.

### Buy credits

Steps 1 to 4 are the same. Then, in the same dispatch, the hub mints tUSD, buys TAO,
buys and burns the subnet's alpha from the subnet's vault account, and spends the
gamma at the service for the payer's address on its chain, booked to that payer
(`GammaSpentByPayer`). The hub emits `CreditsPurchased`. No message returns to the
spoke. If a step fails, all of them are
undone, and the answer is a refund: the vault releases the USDC to the payer.

### Buy and sell a validator basket

1. The payer deposits with the basket as the destination. The portal checks the limits
   of its chain, the basket's hourly rate among them.
2. The hub mints tUSD, buys TAO in the canonical pool, stakes it on root at the
   basket's validator, and counts the new shares.
3. The portal mints the basket's token to the payer.
4. To sell, the holder calls `sell` on the token. The hub unstakes the shares' part
   and pays TAO, tUSD or the stablecoin. If it would pay less
   than the order's minimum, the portal mints the tokens back.

### A refund

If the route fails at any step, the hub discards the changes and answers with a
refund. The vault releases the same coin to the payer. The receipt names the reason.

### The beta allowlist

For the soft launch, root can have the hub serve only the payers on an allowlist
(`Rails.set_beta_allowlist`, `Rails.set_beta_payers`): EVM addresses that sign orders
on a spoke. The hub refunds an order of any other payer, as every order that it cannot
settle (`NotAllowlisted`). The portals do not check the list, so nothing changes on a
spoke when the list goes away. The page reads the list and lets no other wallet send an
order. The list does not bind payments from Bittensor.

The relayer pays the gas of such a refund on the spoke. That is no cheap attack: the
payer paid about as much gas to send the order.

### Leave Bittensor

1. An account calls `Rails.bridge_out` with tUSD or TAO.
2. The hub settles the route and queues the answer.
3. The validators sign it, and a relayer delivers it.

### The vault's interest

1. Anyone calls `Vault.reportInterest()`. The vault sends its surplus, less one dollar,
   as an order of the portal to `TO_INTEREST`. The portal counts it as owed to the hub.
2. The validators attest it like any order. The hub checks that its payer is the
   bridge's portal, mints the tUSD and spreads it over the 10 bins below the pool's
   price, for the protocol. No message returns.

### A message that is not delivered

1. The hub's message waits in its bridge's queue with its signatures, until a relayer
   delivers it. Messages behind it are delivered all the same: the portal takes them
   in any order.
2. If no message is delivered, the queue fills and the portal runs out of order slots:
   it takes no more orders, and payers keep their funds.
3. The newest message says the highest order limit: when that one arrives, the portal
   has all its slots. If no payment follows, anyone calls `Rails.grant_slots(bridge)`
   and the hub sends the limit alone.

### A payment larger than the vault's allowance

1. The hub's answer arrives. The portal records the full amount as owed.
2. The vault releases what its allowance covers. The payee has that part.
3. Later, anyone calls `Portal.claim(payee, coin)`. The vault releases more. This repeats
   until nothing is owed.

## 5. Limits and switches

| Limit | Default | Who sets it |
| --- | --- | --- |
| tUSD mint cap of a bridge | set per bridge | root |
| tUSD mint window of a bridge | set per bridge | root |
| sTAO (canonical TAO) cap of a bridge | 0 until set | root |
| Order slots of a bridge | 16 | root |
| Attestation policy | secp256k1 only | root |
| Alpha cap of a market | set when opened | root |
| Pool fee | 0.3%, from 0.05% to 1% | root |
| Pool swap limit | 2% of the reserve | root |
| Pool flow limit | 20% of the reserve per 300 blocks | root |
| Limits of a chain (hub): escrow, one message, hourly rates, least deposit, basket cap | 50,000 / 2,000 / 5,000 / 2,000 / 5 / 25,000 dollars | root |
| The portal's ceiling for the hub's limits (spoke) | set at deployment, no default | the timelock |
| Cap of a new basket, and how many baskets the hub lists in a block (hub) | `Rails.set_basket_rules` | root |
| A validator kept out of baskets (hub): its basket takes sales only | `Rails.set_basket_blocked` | root |
| The least that a harvest brings at a validator of a basket's list, and for the TAO vault (hub) | 0.1 TAO | runtime constant |
| Vault release limit (spoke) | set at deployment | the timelock |
| Route of a bridge (hub) | set when the bridge is added | nobody, after that |
| Queue of a bridge | 1,024 places: for its messages in line and for the answers that its order slots allow | runtime constant |
| Order slots of a bridge that are out at one time (hub) | none until set: the portal takes no order. Below the places of the queue | root |
| Order limit of a bridge (hub) | 0. The hub raises it as far as the slots and the queue allow, and never lowers it | the hub |
| Bridge validators and the threshold (hub) | none: no order settles | root |
| Confirmations of a chain (hub) | set per chain; 10 blocks on Base | root |
| When totals are sent (hub) | 361 blocks with a change, or a change of 1% | root (`set_totals_policy`) |
| Liquidity Book fee (hub) | base 0.3%, variable as LFJ's, at most 10% | root (`set_fee_parameters`) |
| Fee of a round trip through tUSD, each leg (hub, per chain) | 10 basis points, at most 10,000 | root (`set_tusd_fee`) |

| Switch | Who turns it off | Who turns it on |
| --- | --- | --- |
| The hub (`Rails.set_paused`) | root, guardian | root |
| A bridge (`Tusd.set_bridge_enabled`) | root, guardian | root |
| The beta allowlist (`Rails.set_beta_allowlist`): off by default | root | root |
| The pool (`LiquidityBook.set_enabled`) | root, guardian | root |
| A bridge's start (`Rails.start`): the portal takes no order before it | - | root |
| The portal contract | owner, guardian | owner (timelock) |
| Releases of the vault | owner, guardian | owner (timelock) |

## 6. Who controls what

- On Bittensor, the admin origin of the three pallets is root.
- The guardian is one account that root names with `Rails.set_guardian`. It can only
  pause.
- Each contract's owner is a timelock with a delay of 48 hours. A multisig proposes
  and executes through it. Each contract has a guardian that can only pause.
- The vault and the tokens cannot be upgraded.
- The bridge validators decide which orders and messages are authentic: the threshold
  of them, which root sets. Each validator node operator holds one bridge key.
- The relayers decide nothing. They hold only gas.
- Nobody holds a key of a vault, a basket or an index hotkey: those accounts have none.

Jacob holds the multisig keys at the start. On a public network the guardian is held
by someone else: `DeploySpoke` refuses a guardian that is the owner, and an owner that
is not a timelock of at least 48 hours.

## 7. Decisions of 27 November (section 10.10 of the draft)

| Decision | How it is built |
| --- | --- |
| D3a. A new `pallet-canonical-pool` that reuses the balancer math. It ships off. Anyone adds liquidity. No fixed seed. Limits loosen with depth | section 3.2. Superseded on 2026-12-21: the pool is a Liquidity Book |
| D3b. Fee 0.05% or more, 0.3% by default, paid to the liquidity providers | section 3.2 |
| D3d. Credits have a minimum. Refunds return in USDC | sections 3.3 and 3.5 |
| D3e. Upgradeable contracts: multisig, 48 hour timelock, guardian that only pauses. The USDC is in a vault that cannot be upgraded | sections 3.7 and 6 |
| D3f. Base first | a second spoke is a second bridge. The bridge id was the chain id at first; root now chooses it (section 2) |
| D3g. Canonical TAO. Legacy wTAO is not handled | section 3.3 |
| D3h. Tokens do not rebase. The site shows "worth X alpha" | sections 3.3 and 3.7 |
| D3i. `add_stake_for` later | section 9 |
| D3j. TAO is the only route into alpha | sections 1 and 3.2 |
| Index hotkey: no key, no registration, 8 children and 0 take for it alone | section 3.4 |
| Frontend: the demo page becomes a static route of the Next.js app | `/swap` |

## 8. Decisions that the draft did not cover

The decisions below are kept as they were taken. Those about the gateway contract, the
precompile `0x815`, keepers, `flush` and `send`, message reserves and deferred messages
(among them 15 and 33 to 37) were superseded in December 2026, when the hub took over
the transport: orders arrive as the bridge validators' attestations and the hub's
messages leave through relayers (sections 3.3, 3.6 and 3.8). Decisions about one vault
account for each subnet were superseded by the one alpha vault (section 3.3).

1. **Base branch.** The work is based on `main` at `24e1fc7b1` (spec 497). That
   commit has the swap pallet with the balancer math, and the gamma push model
   (`spend_gamma`, `Services`, the root TAO/USD oracle).
2. **Balancer reuse.** The pool calls `pallet_subtensor_swap::balancer::Balancer` and
   adds a check that a swap never lowers the product of the reserves.
3. **Liquidity is two-sided.** A provider adds both assets in the pool's ratio. A
   one-sided deposit is a swap and a deposit, and it would need its own limits.
4. **The first deposit** must be within 2% of the oracle price.
5. **Limits as fractions.** 2% for one swap, 20% for each direction in 300 blocks.
6. **Credits use the lower of the oracle price and the pool's time-weighted price.**
   The period is 300 blocks.
7. **tUSD minimum balance:** 0.01 tUSD.
8. **Index rule:** the best 8 by dividend of the last epoch, equal parts, each at most
   25%, refreshed once per childkey cooldown, closed at dissolution.
9. **One vault account for each subnet.** It owns the index stake and pays for stakes
   and credits. Staking keeps the existential deposit in the paying account, so the
   first order of a subnet uses that much less, one time.
10. **One market for each netuid for ever** in version 1.
11. **Virtual shares** of 0.001 against the first-depositor attack.
12. **Typed orders, strict order nonces on the hub, once-only answers on the spoke.**
13. **The outbox is pulled.** The gateway sends the hub's messages when it is asked
    to. `flush` and `send` are open to all. Each bridge has its own queue.
14. **Refunded, rejected, skipped.** An order that claims to have burned more than
    the hub let the spoke mint is rejected with no refund: it shows a broken spoke.
    Root can skip an order that cannot be decoded, so that later orders can settle.
15. **The precompile is at `0x815`** and emits no logs. The gateway contract emits
    the events.
16. **The vault on the spoke is the entry point and cannot change.** A payment that
    is larger than the vault's allowance is paid in parts (decision 26).
17. **Holders sell at the token.** No approval is given to the upgradeable portal.
18. **The portal creates the alpha tokens** at its own CREATE2 address. If the hub's
    registry lists another address, the portal reports the mismatch and does not
    fail.
19. **The alpha token has no permit.** Canonical TAO has.
20. **Unpause is the owner's alone**, through the timelock, on each side.
21. **No restricted proxy type** can make the new calls.
22. **The swap page** reads its addresses from a config file. It is not in the site's
    header until the rails are live. In local mode it has a faucet and a test
    account.
23. **Each payment pays for its message, and the hub sets the TAO for a message aside
    before it takes the order.** An order paid an answer fee on the spoke, until
    decision 46 took that fee away. An exit pays the reserve on the hub. Each bridge has its own account on the hub, which
    always holds the reserve for each message that has not left and for each order
    slot that is out. The hub pays the transport's charge from it. Without this,
    refunds could use up the TAO that pays for the answers of other payers and other
    bridges, and a settled order could wait for someone to pay for its answer.
24. **Nothing is ordered for the zero address.** The portal refuses, and the hub
    refunds.
25. **The stablecoin minimum counts whole units** of the stablecoin, not the hub's 9
    decimals.
26. **USDC is paid in parts when the vault's limit is reached.** The portal keeps
    what it owes each address, and anyone can have it paid as the allowance refills.
    The other choice was to refuse a deposit that could later exceed the limit. But
    the hub cannot know at deposit time what a later sale will pay.
27. **The answer fee had no default at deployment.** Decision 46 took the fee away. The
    portal's ceiling for the hub's limits has no default now: the deployer must decide
    it.
28. **No contract catches a failed call.** The first build sent the answers in the
    order's transaction, and caught a failed hand-over so that the order still
    settled. But a transaction with too little gas for the hand-over then succeeds,
    and a relayer that estimates gas sends such transactions. See decision 33 for
    what the gateway does now.
29. **The gateway holds no TAO.** The second build kept the TAO for messages in the
    gateway's account. A new gateway would then start with none of it. Now accounts
    of the hub hold it, and the hub hands the gateway what it pays the transport,
    message by message. A change of the gateway moves nothing. The gateway's account
    must hold the existential deposit before root names it.
30. **The hub pays at most the ceiling for a message, and above the reserve only from
    spare TAO.** Each message has its reserve. If the transport charges more, the hub
    adds the difference from what the bridge's account holds beyond the reserves of
    the messages that have not left, up to the ceiling. So messages that a higher
    charge holds up leave while the account has TAO to spare, and a wrong price from
    the transport cannot take more than the ceiling for a message, nor the reserve of
    another message. Above that, whoever asks the gateway to send the message pays
    the difference, or the message is deferred (decision 34).
31. **An exit pays the reserve, not the charge.** The hub cannot know the charge when
    the exit is made. What is not used stays in the account of the bridge.
32. **The route of a bridge is fixed.** The first build let root change the portal of
    a bridge. But the stablecoin behind the bridge's tUSD is in the vault of the old
    portal, and the answers in the bridge's queue are for the old portal. So a bridge
    keeps its route for ever. A new portal is a new bridge.
33. **Orders and answers do not share a transaction.** Earlier builds sent the
    answers of a bridge in the transaction that settled an order of that bridge. Then
    a transport that failed on the way out also failed the order. Now `handle` only
    settles, and a keeper calls `flush`. The cost is that an answer needs a keeper.
    Exits and token registrations start on Bittensor and always needed one. Anyone
    can be a keeper: `btcli bridge flush` is one call.
34. **A message that is not paid for is deferred, not held.** Earlier builds kept such
    a message at the head of its queue, and the messages behind it waited. Now it
    leaves the queue and keeps its reserve, and anyone can send it later. Only the
    gateway defers, and only a message that the hub and the caller do not pay for. A
    message that the transport refuses is not deferred by the gateway: the gateway
    would have to catch the failure (decision 28). Root can defer it.
35. **The spoke takes the hub's messages in any order.** The transport gives no order,
    and a deferred message can arrive late. Each message is carried out once. An
    alpha token keeps the rate of the newest message that reported one, and counts
    new tokens at the rate that came with them.
36. **Deferred messages fill no queue.** An earlier build counted deferred messages
    against the queue's 1,024 places. Then a backlog that nobody paid for could keep
    every new order out. Now only the messages in the queue and the order slots count.
    A deferred message is bounded by its reserve: the account of the bridge holds one
    for each.
37. **The portal takes an order only with a slot.** The TAO for the answer is on the
    hub, and an operator has to pay it in. Earlier builds let the spoke take orders at all times. If the hub's
    account then ran out, or its messages did not leave, an order waited at the
    transport with its funds locked on the spoke. One build refunded such orders on
    the hub, but a refund is a message too and needs the same TAO. Now the hub sets
    aside the place and the reserve for an answer first, and tells the portal: that is
    a slot. The portal takes no order without one. So a shortage stops orders where
    the payer still holds the funds. The cost is a counter on each side, one field in
    the hub's payments and one new kind of message. Decision 39 says what the field
    carries.
38. **Anyone defers a message that stays at the head of a queue.** A message that the
    transport refuses must not hold the messages behind it for ever, and root must
    not be the only way out. A caller of the gateway cannot be given the right to
    defer at once: a caller chooses the gas, and with too little gas any hand-over
    fails. So the hub goes by time. A message that the gateway can hand over leaves
    within blocks. One that has been the head for 300 blocks may be deferred by
    anyone. It keeps its reserve, and it leaves when the gateway can send it.
39. **The hub sends an order limit, not a number of slots.** The first build of the
    slots sent a count with each message: "take this many more orders". A count is
    lost with its message. If the message stayed deferred, or the portal could not
    carry it out, the portal had no slot while the hub counted all of them as out,
    and the hub sent no more. Now the hub sends a total that only rises: "send the
    orders below this number". Every payment says it, the portal keeps the highest,
    and the messages can arrive in any order, late, twice or not at all. This is how
    QUIC limits streams, for the same reason. The cost is that the hub's count of
    slots is a difference of two numbers and not a number in storage.
40. **Who asks for the order limit alone pays for that message.** The first build let
    anyone have the hub send slots at the cost of the bridge's account, but only while
    at most half of the slots were out. That rule kept spam off the account. It also
    refused the one case that needs the call most: the hub counts all slots as out,
    and their message has not arrived. The hub cannot see what arrived. So the call is
    open at any time, and the caller pays for its message into the bridge's account.
    The price is the bridge's ceiling, the most that the hub pays the transport for
    one message, and not the reserve as for an exit: an exit moves funds, and this
    message moves none, so it must not be able to cost the account anything.
41. **The idle step for index hotkeys has benchmarks, and is charged with time and
    proof.** The first build checked the block's room against a count of reads and
    writes. That weight has no storage proof, so the step could start with no proof
    budget left, and report none. Now the step has two benchmarks: at its worst, and
    when the index on turn is not due. Their weights are not measured yet: only the
    reference machine measures weights, in a run that a maintainer starts. The step
    takes the higher of two things as each weight. One is the step's own bound: its
    storage accesses by count, and a storage proof of every value that it reads at
    its largest. The code states that bound, and tests check it against the encoded
    size of each value. The other is the weight of the benchmark. Until that is
    measured, a measured call that does several times the work stands in for it, for
    the execution time: a registration, and the call that schedules children. The
    subtensor pallet treats every weight that is not measured yet with such a
    stand-in. The bound stays under the measured weight too. A benchmark measures one
    state: its storage proof has the trie of a small chain, and it counts a key that
    is read twice one time. So its proof can be below what a large chain needs, and
    the bound is what holds in every state (decision 44).
42. **The weight of an order is that of its heaviest route.** An order takes one of
    many routes, and the routes differ in cost: one swaps and moves TAO, another
    unstakes on one subnet and stakes on another. The first build measured one route,
    the stablecoin for TAO, and added the staking pallet's own weights for the rest.
    That left unmeasured what the hub itself does on the other routes, and the spend
    for credits. Now `Rails.execute` has seven benchmarks and `Rails.bridge_out` two.
    Each runs one route to its end on the production runtime, through the staking
    pallet, with the hub's vault as the staker. One of them is a route that fails at
    its last step and is refunded. The weight of the call is the highest of its
    benchmarks, and every other route does a part of what one of them does. A test on
    the production runtime runs the same routes on the fixtures that the benchmarks
    use. The cost: a cheap order is charged as the dearest one. Only the gateway makes
    this call.
43. **The order slots stay below the places of the queue.** The slots that are out
    keep their places in the bridge's queue, also while the queue is empty. The first
    build let root set as many slots as the queue has places. With every place taken
    the hub could queue nothing: no exit, and no message that tells the portal its
    limit again. A portal that had missed the limit would then stay without slots,
    with no order to free a place. Now `Rails.set_max_order_slots` refuses a number
    that is not below the places of the queue, so one place at least is always free
    of slots.
44. **The upgrade measures the longest list of parents, and the index reads no longer
    one.** The weight of a refresh must hold in every state, and the rule reads the
    list of parents of each candidate. The limit of 100 parents is younger than some
    lists: testnet has lists of up to 129 entries, and nothing in storage says how
    long the longest is. To read only the length of a list does not help: the chain
    still loads the whole value. So the weight needs a fact about every list, and
    the chain has to read them all once to have it. The first build read them in the
    block of the runtime upgrade. That block then does work that grows with the
    state. Now the upgrade only starts the measurement. The idle time of the blocks
    that follow carries it out, and a pass keeps its place for the next block. A pass
    cannot know how long a list is before it reads it. So it reads a list only while
    the block has room for the largest list that storage can hold: 32 MiB, the most
    that the runtime can allocate at one time, and so the most that it can ever have
    written as one value. Then it charges the list for the bytes that it has. So a
    pass never uses more than it was given, whatever the lists are. When every
    list is read, the chain records the longest length. The genesis of a new chain
    records zero. The weights and the benchmark cover lists of 256 entries, and no
    index opens on a chain where the record is above that, or where there is no
    record yet (`ParentKeysTooLong`). No list above the limit grows, so the record
    stays true; `try_state` checks it against every list. The costs: no index opens
    in the first blocks after the upgrade, and a chain with a longer list has no
    index hotkeys until a later runtime deals with that list. No public network is
    such a chain. The other ways were worse. To mark each long list and skip its
    validator needs a mark that nothing clears. To add the measured length to the
    weight makes the weight of a call depend on storage.
45. **The reserve of a bridge is never zero.** The first build let root set a reserve
    of zero, for a transport that charges nothing. But the reserve is what bounds the
    messages that have not left: each has one reserve behind it in the bridge's
    account. With a reserve of zero, a message of the order limit cost its caller
    nothing, and deferred messages could collect without end. Now
    `Rails.set_message_reserve` refuses zero (`ZeroReserve`), so every message that
    waits has TAO behind it, and who asks for a message of the limit always pays.

### Decisions of 2 December (the multichain bridge)

The owner decided these. Where the draft of the standard says otherwise, the decision
holds.

46. **The protocol pays for the transport, in both directions.** A payer needs USDC
    and the gas of its own transaction. A deposit takes no coin, and pays no interchain
    gas paymaster. The portal pays the transport's charge for an order from coin that
    the protocol keeps at it. The protocol's relayers ask no payment and pay the gas of
    each delivery, a refund's too. The answer fee of decisions 23, 27 and 37 is gone.
    What stops a payer from wasting the protocol's gas is the least deposit, in the
    limits of the chain.
47. **Limits in dollars for each chain, on the hub.** An escrow cap, a limit for one
    message, hourly rates for the chain, for each subnet and for each basket, with
    windows that refill linearly. Only root sets them, and the change goes to the
    portal in a message. The portal applies them under a ceiling that only its
    multisig and timelock move. The first values are tight (section 3.10).
48. **Credits are pushed, in one dispatch.** The deposit becomes credit at the service
    for the payer in one call on Bittensor. Nothing rests in a deposit in between. No
    service pulls from a payer, and no spender of that kind exists.
49. **A payer is a chain and an address.** Contract wallets pay from the start. The
    chain id is in the storage key and in the event, never the bare address. A
    service verifies a contract wallet with ERC-1271 on the payer's chain, and with
    EIP-6492 before the wallet is deployed.
50. **`GammaSpent` stays.** A spend by a hotkey emits `GammaSpent` and `GammaSpentV2`,
    with no plan to remove either. A spend through a bridge emits `GammaSpentV2` only.
51. **One bridge signer for each validator node, and more than two thirds of them.**
    The signer is a sidecar with a key of its own. The module is
    `messageIdMultisigIsm`.
52. **Bittensor to Base waits for GRANDPA. Base to Bittensor waits 10 blocks of Base,**
    and not for Ethereum. The buffer can be set.
53. **Lock-and-mint is not built.** Its call, its kind of message and the place of its
    token are reserved and refuse. The shape of the token and the unlock are not
    decided.
54. **A paused hub sends no refund.** A pause is for the case that something is wrong
    with the messages. So a paused hub takes no order and queues no message. The order
    stays with the transport. When root resumes, the hub settles it, or refunds it if
    its deadline has passed. A pool or a subnet that is switched off is another case:
    the hub takes the order and refunds it at once.
55. **A basket stakes TAO on root, and claims with the chain's claim.** Section 3.11
    says why it does not call `stake_into_basket`. The basket's keyless account takes
    the place of an index hotkey, because root has no child keys.
56. **Yield enters a basket's index over one day.** The other choice was to raise the
    index at each harvest. Then the timing of a harvest could move value between
    holders.
57. **The hub measures what a basket holds.** It does not assume that a stake or an
    unstake moved the amount that it asked for. Whatever is in the basket's account
    counts for the shares.
58. **A basket whose stake moved stops.** The other choice was to go on with a lower
    index. Then a validator that swapped its hotkey could buy shares too cheap.
59. **The staking pallet protects the hub's accounts, without state.** Each unstake
    reads the stake at every hotkey of the account's list, so the list of a vault is
    a part of the weight of every sale. An account of the hub cannot set the flag
    that refuses hotkeys from others. The staking pallet knows such an account by the
    first bytes of its id and refuses for it: a transfer of stake at a new hotkey,
    and every swap of a coldkey into it. A flag in storage for each vault was the
    other choice: it would need a write when a vault is made, and it would miss a
    vault that the hub has not made yet.
60. **The weight counts the list of a vault as it is.** The other choice was to
    refuse a vault that has hotkeys which the hub did not put there. Stake that was
    sent before the runtime had decision 59 would then stop the market of a subnet,
    at the price of a small transfer. A basket has another number to open under, so
    there the hub does refuse (`BasketAccountInUse`). A list that was filled to its
    256 hotkeys before the upgrade still stops a subnet's vault: the check before
    mainnet looks for it (section 11).
61. **A basket trades for the stablecoin, TAO and tUSD, and nothing else.** The hub
    takes only the routes that a benchmark measures. A trade of a basket for an alpha
    token is two orders.
62. **A harvest takes any validator.** A validator leaves a basket's list when its
    stake is gone, and what the basket earned there since the last harvest is claimed
    by a harvest at it afterwards. The other choice was to claim inside the rebalance
    and to keep the validator until its claim went through. Then the rebalance must
    declare the weight of each such claim, which for a validator with a large fund is
    most of a block: two of them and no rebalance fits a block. And a validator whose
    claim fails would keep one of the eight places.
63. **A list can leave out a validator at which the basket has nothing.** The first
    rule was that a new list names every validator of the list in force. Then a basket
    with 8 validators could not follow one of them to a new hotkey: the list had no
    room for a ninth, and the old hotkey could not leave while the basket was stopped.
    The holders could not sell until a runtime upgrade. Now the new hotkey takes the
    place of the old one. What the basket has at a validator that a list leaves out,
    when that list comes into force, is unstaked to the basket's account.
64. **The account of a basket stakes at 64 hotkeys at most.** The weight of a harvest
    and of a rebalance must hold for the longest list that the basket's account can
    come to have, and it must fit in a block. With the 256 hotkeys of every coldkey
    it does not fit (section 3.11). The other choices were worse. A bound for the
    list "as it is, and a few more" does not hold for a call late in a batch. A
    harvest in two calls, the claim and then the unstake, would leave stake out of
    the basket's count between them. The cap is for the accounts of baskets alone.
    A basket opens only at an account that stakes nowhere, so nobody can fill its
    list before. The vault of a subnet has no such choice of account: a lower cap
    there would make it cheaper to stop a subnet's market before the upgrade.
65. **A harvest brings at least 0.1 TAO.** A rehearsal on a copy of mainnet's state
    showed what a small claim loses (section 3.11): the staking pallet leaves the
    parts that are too small to sell in the validator's fund. Anyone can harvest, so
    anyone could make a basket claim while most of what it earned is that small, at
    the price of the claim's fee. The other choices were worse. A harvest that only
    root or a keeper may send puts the holders' yield in one party's hands. A limit
    of one harvest a day does not help a small basket, which earns less than the
    least in a day. The least is a constant of the runtime, and the staking pallet's
    floors are root's to set: if root raises them, the least rises with an upgrade.
    The cost is that a small basket harvests rarely, and that what it earned is not
    in its index until then. The TAO vault follows the same rule.
66. **A deployment that is not the canonical one labels its tokens.** A test with real
    money on a public chain must not create a token that a wallet shows as
    "Bittensor (TAO)". So a portal takes a label when it is initialized: a text
    before the name and a text before the symbol of every token that it creates
    (`Portal.label`). Nothing changes it afterwards. The canonical deployment gives
    none, and its tokens have the names of section 3.7. The pilot gives
    `TEST unofficial` and `TEST-`: canonical TAO is there "TEST unofficial Bittensor"
    (`TEST-TAO`). The label is not part of a token's address, so the hub lists the
    same address whatever a deployment is called. The other choice was a second set
    of token contracts for tests: a test would then run other code than the one it
    tests. The label keeps an honest test apart. It does not stop a dishonest copy:
    what makes a token canonical is its address in the hub's registry (risk 63 in
    `AUDIT.md`).

## 9. Room for what is not built

- **`add_stake_for`.** An order would name a hotkey and a coldkey on Bittensor, and the
  hub would stake for that coldkey and send no answer. The order has a version
  field, so a second layout can carry two accounts. The staking interface
  (`RailsStaking`) gets one more function. Nothing else changes.
- **More spokes.** A spoke is a bridge id, a portal and a vault. The hub's limits are
  per bridge already.
- **A gamma token.** Section 3.12 lists what is reserved for it.
- **A second chain.** The limits are per chain already, and the nonces, the queue and
  the escrow per bridge. A payer on another chain has that chain's id.

## 10. Run it

```bash
cargo test -p pallet-rails -p pallet-tusd -p pallet-liquidity-book   # the hub
just rails-contracts # the contracts' unit, fuzz and invariant tests
```

`contracts/evm/script/DeploySpoke.s.sol` deploys the contracts of a spoke: see
[operate the bridge](/docs/guides/bridge-operations). The test
deployment of December 2026 (a clone of mainnet as the hub, Base Sepolia as the spoke)
runs the node's relayer (`--rails-relayer`).

## 11. Before mainnet

- Measure what the reference machine has not measured: the weights of the tUSD
  pallet, and the two benchmarks of the idle step for index hotkeys in the subtensor
  pallet. Those values are placeholders and stand-ins. The weights of the hub and of
  the pool are measured (risk 1 in `AUDIT.md`): measure them again after a change to
  a call. The repository has a workflow for this. The label `run-benchmarks` starts
  it for every pallet, which takes about three hours. A maintainer can start it by
  hand for chosen pallets and benchmarks, which takes minutes.
- Raise `spec_version`. The upgrade then starts the measurement of the longest list
  of parents, and the next blocks carry it out. Read
  `SubtensorModule.LongestParentKeys` after that: 61 is expected on mainnet, and no
  index opens above 256 or before there is a value (decision 44).
- Decide the fee baselines for the new calls.
- Finish an external audit.
- Have each validator node operator put a bridge key in its node's keystore, set the
  RPC endpoints of the spokes in the offchain database, and announce the key's address.
  Register the set on the hub and set a threshold above two thirds; deploy each portal
  with that set.
- Run at least two relayers and fund their accounts on the spokes.
- Set the limits of each chain and the portal's ceiling. Decide the least deposit from
  what one delivery costs.
- Set the rules of the baskets (`Rails.set_basket_rules`: cap, listings a block) and
  keep out the validators that should not have one (`Rails.set_basket_blocked`). Check `RootStakeUnlockInterval` (section 3.11). Run a program that harvests when a
  claim is worth its fee, and check the staking pallet's floors for a claim against
  the least harvest (decision 65).
- Rehearse the launch on a copy of mainnet's state, with the runtime that will be
  deployed, as the test deployment of December 2026 does. The first rehearsal showed what the
  rig cannot: what a claim costs and loses at a large validator, that an order above
  2% of the pool's reserve is refunded whatever the chain's limits allow, and that
  credits wait for the pool's first hour.
- Read `SubtensorModule.StakingHotkeys` and `SubtensorModule.OwnedHotkeys` of the alpha
  vault (`ALPHA_VAULT_ACCOUNT`) before the upgrade. Both lists are empty unless someone
  sent stake there before the runtime protected the hub's accounts. The vault stakes at
  one index hotkey for each subnet with a market, so every sale of an alpha token reads
  the stake at each of them: with 128 markets that is 128 reads, within the cap of 256.
  Do the same for the account of each basket's number (`bkt/`), or take another number.
- Deploy the timelocks, the vault, the portal and its security module, and transfer
  nothing to a plain account.
- Set the caps low at the start. Enable the bridge, then the pool.
- Start each bridge (`Rails.start`): it needs the bridge validators, gives the bridge
  the default 16 order slots unless root set others, and queues the start and the
  first order limit. The portal takes no order before both arrive.
- Check the route of each bridge before it is added. It cannot change.
- Run the oracle feed and watch the relayers: a message that stays in a queue with its
  signatures is one that no relayer delivered, or that the portal refuses. Section 11
  of `AUDIT.md` says who acts on each. Send `Vault.reportInterest()` from time to time,
  or let anyone do it: the interest becomes the protocol's liquidity in the pool.
