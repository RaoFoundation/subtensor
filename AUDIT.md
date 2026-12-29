# Canonical rails: audit guide

This file is for the auditor of the canonical rails. It lists what to review, whom the
system trusts, what each privileged party can do, what must always be true, and the
risks that are known and accepted.

The design is in [`docs/design/canonical-rails.md`](docs/design/canonical-rails.md). Read
it first. This file uses its words: hub, spoke, portal, vault, gateway, bridge, order,
answer.

## 1. Scope

| Part | Files | Lines |
| --- | --- | --- |
| tUSD | `pallets/tusd/src/lib.rs` | 470 |
| Canonical pool | `pallets/canonical-pool/src/{lib,math}.rs` | 1,010 |
| Hub: orders, queues, vaults, registry | `pallets/rails/src/{lib,router,types,runtime_api}.rs` | 3,370 |
| Hub: the limits of a chain | `pallets/rails/src/limits.rs` | 230 |
| Hub: validator baskets | `pallets/rails/src/baskets.rs` | 680 |
| Index hotkey | `pallets/subtensor/src/staking/index_hotkey.rs`, `pallets/subtensor/src/migrations/migrate_measure_longest_parent_keys.rs` | 750 |
| Staking for the hub, on subnets and on root | `pallets/subtensor/src/staking/rails.rs` | 250 |
| Credits for a bridged payer, and the second event of a spend | `do_spend_tao_at_service` and `do_spend_gamma` in `pallets/subtensor/src/subnets/gamma.rs` | 80 |
| Shared types | `common/src/rails.rs` | 650 |
| Precompile and wire format | `precompiles/src/{rails,rails_wire}.rs` | 2,200 |
| Runtime wiring | `runtime/src/lib.rs`, `runtime/src/proxy_filters/` | small |
| Contracts | `contracts/evm/src/**` | 2,100 |

The counts include comments and the unit tests that are in those files.

Changes to existing code are small. Review them as a diff against `main`:

- `pallets/subtensor`: the index hotkey's exceptions in the childkey, take, registration
  and hotkey-swap paths; the credits path; the cleanup at dissolution; a refresh of one
  index in `on_idle`; a measurement of the longest list of parents, which a migration
  starts and `on_idle` carries out, with its check in `try_state` and one line in the
  genesis.
- `pallets/swap`: one line. The `balancer` module is public, so that the pool can call it.
- `pallets/admin-utils`: one new variant of the precompile enum.
- `runtime` and `precompiles`: the wiring, the proxy call groups and the registry entry.

Not in scope: the swap page, the release notes on the website, btcli, the local rig,
Hyperlane itself, OpenZeppelin, the swap pallet's balancer math, the gamma pallet code
that exists on `main`, and the root staking and root claim code that exists on `main`.
The verifier of `btauth/1-evm` in the SDK (`sdk/python/bittensor/http_auth_evm.py`) is
reference code for services. It guards no funds of the rails.

## 2. The system in short

```text
 spoke (Base)                                hub (Bittensor)
 ------------                                ---------------
 payer -> Vault.deposit --+
 payer -> Token.sell -----+-> Portal --[transport]--> Gateway -> precompile 0x815
                                                                    |
                                               pallet-rails  <------+
                                               |  tusd: mint and burn per bridge
                                               |  canonical-pool: tUSD <-> TAO
                                               |  subtensor: stake at the index hotkey,
                                               |             or burn alpha for credits
                                               v
 Vault.release  <--+                         one queue of answers for each bridge
 Token.mint  <-----+-- Portal <--[transport]-- Gateway.flush
```

Value moves on one route: stablecoin, tUSD, TAO, and then alpha and credits, or a
validator basket. Each order is settled in one extrinsic, or it is refunded in full.
Each chain has limits in dollars, and the hub applies them to every message.

## 3. Trust assumptions

Each line is something that the system assumes. If it is false, section 5 says how
much can be lost.

1. **The transport's security module is honest in both directions.** A message that
   the module accepts is taken as authentic. On Bittensor the gateway names its module.
   On the spoke the portal names its module. The module is Hyperlane's
   `messageIdMultisigIsm` with the bridge signers: one for each validator node of
   Bittensor, each with a key that is not a session key. A message needs the
   signatures of more than two thirds of them. So a forged message needs more than two
   thirds of the signer keys, and messages stop when a third of the signers are off.
   The set is fixed in the module, and the owner names the module.
2. **Root on Bittensor is honest.** Root is the admin origin of the three pallets. Root
   can also upgrade the runtime, so this adds no trust to what Bittensor has already.
3. **The owner of the contracts is honest, or is seen in time.** The owner is a
   timelock of 48 hours behind a multisig. Every change is public for 48 hours before
   it takes effect.
4. **The guardians act in time.** A guardian can only pause. If no guardian acts, the
   limits of section 5 still hold.
5. **The stablecoin is worth a dollar and its contract is honest.** tUSD is one for one
   with the units in the vault. The rails do not insure a depeg, a freeze or a
   blacklist by the issuer.
6. **The root TAO/USD oracle is honest and live.** It is the same feed that gamma uses
   on `main`. It prices credits and the pool's first deposit. Section 6.4 bounds what
   a wrong feed can do.
7. **Bittensor's EVM runs the precompile as written**, and the spoke runs the EVM as
   written. The contracts need the Cancun opcodes.
8. **Someone keeps the transport running.** A relayer delivers messages. A keeper
   asks the gateway to hand the hub's messages to the transport: no message leaves
   the hub without that call. The protocol's operator funds the relayers on both
   chains, the coin at the portal that pays the transport, and the accounts of the
   bridges on the hub. All three are needed for liveness only, not for safety.
   Anyone can be a relayer or a keeper.
9. **Base does not reorganise deeper than the signers' buffer.** A signer attests a
   block of Base 10 blocks after the sequencer made it. It does not wait for Ethereum
   to finalize that block. If Base reorganised deeper, the hub would have settled an
   order whose deposit is gone. The limits of the chain bound that loss (section 5).
   In the other direction a signer attests only blocks that GRANDPA finalized.
10. **Root staking is as the staking pallet has it.** A validator basket holds stake at
   root validators. What that stake earns, what a claim pays and whether the stake can
   leave are the chain's rules, and this change does not alter them.

The hub does not trust the spoke's accounting. The hub keeps its own count of every
canonical token that it let each spoke mint, and takes a burn only up to that count.

## 4. Privileged parties

### 4.1 On Bittensor

| Party | Can | Cannot |
| --- | --- | --- |
| Root | Add a bridge with its route, and change its mint cap and mint window (`Tusd.set_bridge`). Enable a bridge. Set the gateway account and the guardian. Enable the pool. Set the pool's fee from 0.05% to 1%, and its swap limits. Open and list markets, set the caps. Set the message reserve and ceiling of a bridge. Register and correct registry entries. Skip an order. Set how many order slots a portal can have, below the places of the bridge's queue. Defer the message at the head of a queue. Set the limits of a chain and the hourly rate of one subnet on it. Open a validator basket, set its cap, list its token, and schedule its validators, weights and caps. Pause and resume. | Mint tUSD without a bridge. Put new weights of a basket in force by a call of these pallets before their delay has passed. Drop a validator from a basket while it holds the basket's stake. Move user balances by a call of these pallets. Change the route of a bridge: its chain, transport domain, portal and stablecoin are fixed when it is added. Remove a message of the hub: a deferred message stays in the hub until the gateway sends it. |
| Guardian (one account, named by root) | Pause the hub. Disable a bridge. Disable the pool. | Resume anything. Change any setting. Move funds. |
| Gateway account (the mapped account of the gateway contract) | Call `Rails.execute`, `Rails.ack_outbound` and `Rails.defer_outbound`. Take a message out of the hub: the head of a queue, or a deferred message. Say what the transport charges for it, and receive that much from the account of the message's bridge. Defer the head of a queue. | Choose the bridge of an order: the hub derives it from the transport's origin and sender. Settle an order out of sequence, or a second time. Receive more for a message than the hub's limit: the reserve of the bridge and what its account can spare, up to the ceiling. Receive anything without taking a message out of the hub. Take a message that is behind the head of its queue and not deferred. |
| TAO/USD oracle (one account, named by root) | Feed the TAO price. | Raise the accepted price faster than about 2% per hour. |
| Anyone | Swap, add and remove liquidity in the pool. Transfer tUSD. Pay through `Rails.bridge_out`. Pay TAO into the message account of a bridge (`Rails.fund_messages`). Have the hub send a portal its order limit in a message of its own, at any time, and pay the bridge's ceiling for that message (`Rails.grant_slots`). Defer a message that has been at the head of a queue for 300 blocks (`Rails.defer_outbound`). Have the hub send a portal the limits of its chain again (`Rails.send_bridge_limits`). Claim what a basket's stake earned at one of its validators (`Rails.harvest_basket`), and rebalance a basket once in a basket period (`Rails.rebalance_basket`). | Take TAO out of such an account. Choose where a basket stakes, or what a rebalance moves: the weights that root set decide. Give a portal more slots than root allows, or than the bridge's queue and account have room for: the hub alone raises the order limit. Lower the order limit. Spend the account's TAO on a message of the limit: the caller pays for it. Defer a message that the gateway handed over in time, or remove one. |

Root adding a bridge with a hostile portal is the same power as minting tUSD up to
that bridge's cap. The cap and the window are the bound.

### 4.2 On Bittensor's EVM: `Gateway`

| Party | Can | Cannot |
| --- | --- | --- |
| Owner (timelock) | Upgrade the contract. Set the security module and the guardian. Resume. | Act in less than 48 hours. |
| Guardian | Pause. | Resume. Change a setting. |
| The transport's Mailbox | Deliver a message to `handle`. | Have the gateway hand a message to the transport: `handle` only settles the order. |
| Anyone | Call `flush`: hand to the transport what the hub queued for one bridge. Call `send`: hand over one deferred message. With both, pay what the transport charges above what the hub pays. Send TAO to the contract: it pays for no message. | Change what is sent, or where. Spend the hub's TAO beyond the hub's limit for a message. Defer a message that the hub pays for. Remove a message. |

An upgrade of the gateway can call `Rails.execute` with any order from a registered
portal's address. This is the largest power in the system on the hub side. Its bounds
are the hub's caps (section 5).

The gateway holds no TAO between transactions. The TAO that pays the transport is in
the hub's accounts, one for each bridge. An upgraded gateway could ask the hub for its
limit for each message that has not left and keep the TAO. The bound is one ceiling
for each such message, and never more than the accounts hold. That TAO pays for
messages. It is not payers' money. An upgraded gateway could also take a message out
of the hub and not hand it to the transport. Then the payment that the message
orders does not arrive on the spoke until the owner corrects it. What backs that
payment stays where it is: the stablecoin in the vault, the TAO in the hub's reserve,
the stake in the hub's vault.

### 4.3 On a spoke: `Portal`, `Vault`, tokens

| Party | Can | Cannot |
| --- | --- | --- |
| Portal owner (timelock) | Upgrade the portal. Set the gateway address, the security module, the hook, the guardian, and the ceiling for the hub's limits. Take back the coin that pays the transport. Resume. | Act in less than 48 hours. |
| Portal guardian | Pause the portal: no new orders and no answers. | Resume. |
| Vault owner (timelock, fixed at deployment) | Set the release limit and the guardian. Resume releases. | Upgrade the vault. Withdraw. Change the portal or the stablecoin. |
| Vault guardian | Stop releases. | Resume. Stop deposits: these follow the portal's pause. |
| Portal (as a contract) | Release from the vault inside the rate limit, and no more than it counts in escrow. Mint the canonical tokens. Create alpha tokens and basket tokens. Take an order while it holds an order slot: while the order's nonce is below the highest order limit that the hub has sent. Refuse a deposit that does not fit its copy of the limits of its chain. Pay the transport's charge for an order from its own coin. | Apply a limit above its ceiling. Take tokens from a holder. Move a payer's stablecoin: approvals are to the vault, which pulls only in `deposit`, from the caller. Take an order without a slot from the hub. |
| Token holder | Transfer. Sell own tokens (`sell`). | |
| Anyone | Call `Portal.claim(address)`: have the vault release, inside its limit, what the portal owes that address. Send the portal coin for the transport's charge. Deposit from a contract: nothing asks for a key. | Direct a payment to another address. Take the portal's coin. |

The vault and the tokens are not upgradeable and have no owner functions beyond the
table.

An upgrade of the portal can mint canonical tokens on the spoke without limit, and can
release the vault's stablecoin at the rate limit. Tokens that the hub did not count
cannot be redeemed at the hub (invariant I5), so they are worthless there. They could
still be sold to third parties on the spoke before the fraud is seen. This is why the
owner is a timelock and why the guardian exists.

## 5. What a failure can cost

| Failure | Worst case | Bound |
| --- | --- | --- |
| The security module on Bittensor accepts forged orders from a real portal's address | tUSD minted without backing, then sold in the pool or bridged out | The bridge's mint cap and mint window. The pool's 2% swap limit and 20% flow limit. The guardian can disable the bridge and the pool. |
| The security module on the spoke accepts forged answers | Stablecoin released from the vault. Canonical tokens minted on the spoke. Forged debts on record in the portal | The vault's release limit per period, then the guardian's pause. Tokens that the hub did not count do not redeem. The owner clears forged debts by an upgrade before the vault resumes (risk 10). |
| The gateway is upgraded with hostile code | As forged orders | As above, after 48 hours of notice |
| The portal is upgraded with hostile code | As forged answers | As above, after 48 hours of notice |
| One bridge is compromised in any way | That bridge's cap of tUSD. That bridge's vault | Other bridges: a bridge burns only its own outstanding tUSD, so it cannot release another vault's stablecoin |
| The oracle feeds a wrong TAO price | Credits are valued wrong | The lower of the feed and the pool's time-weighted price counts. The feed can rise only about 2% per hour. Too few credits: the buyer's minimum refunds the order |
| A subnet's pool is pushed up before a credits order | Fewer credits for the buyer | Alpha counts at the lower of the slow price and the spot price. The buyer's minimum refunds the order |
| The canonical pool is pushed before an order | A worse price for the payer | The order's minimum. The swap limits make a large push take many blocks |
| A person sends many orders that must be refunded, or many small exits | The protocol pays for their messages: the gas of the relayers and the keeper, and the transport's charge from the message account of that bridge | A deposit is at least the least deposit of its chain, 5 dollars at the start, and costs its payer the gas of a transaction on the spoke. The order slots bound how many orders are on their way at one time. Each exit pays the reserve on the hub. The hub takes an order only if the account holds the reserve for its answer. Root raises the least deposit. No other bridge is touched |
| More than two thirds of the bridge signers collude, or their keys are stolen | Forged orders on Bittensor and forged answers on the spoke | As the first two lines, and the limits of the chain: at the start 2,000 dollars a message, 5,000 dollars an hour for the chain in each direction, 50,000 dollars in escrow. A forged deposit for tUSD followed by a real exit of that tUSD nets in the chain's windows and leaves the escrow where it was, so such round trips are bounded by the chain's gross window instead: every message counts there in full and netting never lowers it, three times the hourly rate, 15,000 dollars an hour of the stablecoin paid out at the start. The bridge's tUSD mint window bounds the forged deposits too. The guardians pause |
| Base reorganises deeper than the signers' buffer of 10 blocks | The hub has settled orders whose deposits are gone: tUSD without backing | The limits of the chain, as above. The guardian disables the bridge. A longer buffer costs every deposit that much time |
| A relayer's or the keeper's key is stolen | The gas that the account holds | Those keys have no right on either chain |
| The portal's coin for the transport runs out | A deposit or a sale reverts with `TransportNotFunded`, and the payer keeps the funds | Anyone sends the portal coin |
| A validator of a basket swaps its hotkey, so the basket's stake there moves to a hotkey that the basket does not list | The basket takes no order, harvest or rebalance. Orders are refunded. Holders wait | Nothing is lost. Root lists the hotkey that holds the stake, the weights wait 48 hours, and a rebalance puts them in force. A share is then worth what it was (I63) |
| The message account of a bridge runs low | The hub raises the order limit of the bridge by fewer slots with each answer, and then by none. The portal takes no order: a deposit or a sale reverts, and the payer keeps the funds. Every order that was taken has its answer, and every message that the hub holds can still leave: the reserves are in the account | Anyone pays in (`Rails.fund_messages`), and anyone has the hub raise the limit and send it (`Rails.grant_slots`). The other bridges go on |
| The transport charges more for a message than the reserve of its bridge | The hub pays the difference from what the bridge's account can spare, up to the ceiling. If the account has nothing to spare, or the charge is above the ceiling, the message is deferred: it stays in the hub with its reserve, and the messages behind it go on. Deferred messages take no place in the queue, so the bridge still takes orders | Anyone pays into the account (`Rails.fund_messages`), and a keeper sends the deferred messages. Anyone calls `Gateway.send` and pays the difference. Root raises the ceiling. The hub never pays more than the ceiling for one message, and never uses the reserve of another message |
| The hub's messages to a spoke do not leave for a long time: nobody pays the difference, the transport refuses them, or no keeper runs | The order limit that the messages carry does not reach the portal. After at most as many orders as the portal has slots, it takes no order: the payers keep their funds | Every order that was taken has the place and the reserve for its answer, so the hub settles or refunds it. Nothing waits at the transport for lack of room. The portal takes orders again when one message with the limit arrives: the newest says the highest |
| A message that carries the order limit never arrives: it stays deferred, the transport loses it, or the portal cannot carry it out (a payment that the stablecoin refuses) | The slots that the hub added with that message are not at the portal. The hub counts them as out | The limit is a total, and every later message says it as it is then. The next payment to the portal brings every slot. If no payment follows, anyone has the hub send the limit alone (`Rails.grant_slots`), for the bridge's ceiling: a keeper does. No slot counts twice if the first message arrives later |
| The transport refuses one message to a spoke | That message stays at the head of its queue, and the messages behind it wait: for at most 300 blocks, one hour | No order is undone: an order and its answer never share a transaction. The messages to other spokes are in other queues. A keeper sees the state and raises an alert. After 300 blocks at the head, anyone defers the message (`Rails.defer_outbound`), and the ones behind it go on. Root can do so at once (section 11) |
| No keeper runs | No message leaves the hub: answers, exits and token registrations wait | The hub holds each message with its reserve. Anyone can be the keeper: `Gateway.flush` has no access control, and `btcli bridge flush` calls it |
| Root names a new gateway account | Nothing | The TAO for messages is in the hub's accounts. A new gateway is paid from them as the old one was |
| A spoke is to move to a new portal | Nothing | The route of a bridge cannot change, so its tUSD stays backed by the vault of its portal and its queued answers go to that portal. The new portal is a new bridge with its own cap |
| A sale or a refund pays more USDC than the vault's allowance | The payee gets a part now and waits for the rest | The portal records the debt and pays it in parts (`Portal.claim`). The release limit still bounds what a forged answer can take in a period |

## 6. Invariants

Each invariant names where the code keeps it and where a test checks it.

### 6.1 tUSD (`pallets/tusd`)

- **I1.** Total issuance equals the sum of balances and equals the sum of what the
  bridges have outstanding. `do_try_state`; unit tests after each operation.
- **I2.** A mint never takes a bridge above its mint cap, nor above what its window
  allows. `Pallet::mint`.
- **I3.** A bridge burns at most what it has outstanding. `Pallet::burn`.
- **I4.** An account holds zero or at least the minimum balance. `credit`, `debit`.
- **I34.** The route of a bridge never changes after the bridge is added
  (`set_bridge`). So what a bridge has outstanding stays backed by the vault of its
  portal, and the answers in its queue go to that portal. Test
  `the_route_of_a_bridge_is_set_once`.

Across the chains: the vault of a bridge holds at least that bridge's outstanding
tUSD, in the stablecoin's units. The hub mints only for a deposit that the portal
reported, and tells the vault to release only what it burned. Checked by the invariant
test `invariant_TheVaultCoversEveryDollarOwed`.

### 6.2 Canonical pool (`pallets/canonical-pool`)

- **I5a.** The pool account holds at least the recorded reserves. `do_try_state`.
- **I6.** A swap never lowers the product of the reserves. Checked in the swap itself
  after the balancer computes the amounts.
- **I7.** Adding or removing liquidity never lowers either reserve per share. Share
  math rounds against the provider.
- **I8.** After the first deposit, both reserves stay at or above the minimum reserve
  and the share supply stays above zero.

### 6.3 Hub (`pallets/rails`)

- **I9.** The reserve account holds at least the sum of canonical TAO that the hub
  let all spokes mint. `do_try_state`.
- **I10.** The shares of a market equal the sum of the alpha tokens that the hub let
  the spokes mint for it. `do_try_state`.
- **I5.** The hub takes a burn of a canonical token only up to the supply that it
  counted for that spoke (`ensure_backed`, `collect`, `redeem_shares`). An order that
  claims more is rejected and is not refunded.
- **I11.** Each order nonce of a bridge is settled at most once, in sequence
  (`NextOrder`). Each answer has a nonce that is issued once (`NextMessage`).
- **I12.** An order changes state only if its whole route succeeds. Otherwise the only
  changes are the nonce, the receipt and one refund answer (`settle`, a storage
  layer).
- **I13.** An order leaves nothing in the hub account. Every step moves an amount that
  it was given, never a balance that it read. Unit tests assert an empty hub account
  after each order. This is not in `try_state`, because anyone can send funds to
  that account.
- **I29.** The message account of a bridge holds, on top of the existential deposit, at
  least the bridge's reserve for each message of the bridge that has not left, in its
  queue or deferred, and for each of its order slots that are out (`backed`).
  `do_try_state` checks it. Five places keep it: a message is queued only if it still
  holds (`ensure_room`), the order limit rises only as far as it still holds
  (`grantable`), a
  message that leaves takes at most its reserve and what the account holds beyond the
  reserves in use (`message_limit`, `ack_outbound`), a message that is deferred moves
  no TAO (`defer_outbound`), and the reserve rises only if the account covers the
  reserves in use at the new reserve (`set_message_reserve`). Tests
  `a_bridges_account_holds_the_reserve_for_each_queued_message`,
  `a_dear_message_never_takes_the_reserve_of_another`,
  `a_deferred_message_keeps_its_reserve_and_the_ones_behind_it_leave` and
  `the_reserve_rises_only_if_the_account_covers_the_queue`.
- **I30.** TAO leaves the message account of a bridge only when the gateway takes a
  message of that bridge out of the hub: what the gateway says the transport charges,
  at most the bridge's ceiling (`ack_outbound`). So one bridge never spends what was
  paid in for another, and the hub pays a bounded price for each message. Tests
  `one_bridge_never_spends_what_was_paid_in_for_another`,
  `the_hub_pays_what_the_transport_charges_up_to_the_reserve`,
  `a_charge_above_the_reserve_is_paid_from_what_the_account_can_spare`,
  `a_new_gateway_is_paid_from_the_same_accounts` and
  `message_accounts_hold_under_random_operations`: 12,000 random steps on two bridges,
  with messages that are deferred and sent later, against a separate count of what
  each account can pay. The e2e checks on real chains that the account paid exactly
  what the transport charged, and that the gateway's balance did not change.
- **I35.** The hub never drops a message. A message leaves `Outbox` only in
  `ack_outbound`: in the transaction in which the gateway pays the transport and
  hands it the message. A deferred message stays in `Outbox`, and `Deferred` counts
  it. The gateway can take the head of a queue and the deferred messages, and nothing
  else. `do_try_state` checks that every message from the head of a queue on is
  there, that the messages below the head are as many as `Deferred` counts, and that
  a queue holds at most `MaxOutbox` messages. Tests
  `a_deferred_message_keeps_its_reserve_and_the_ones_behind_it_leave`,
  `the_admin_defers_a_message_that_the_transport_does_not_take` and, through the
  precompile, `the_gateway_defers_a_message_and_sends_it_later`.
- **I38.** A deferred message takes no place in a queue. Only the messages in line
  and the order slots that are out count against `MaxOutbox` (`ensure_room`). A
  deferred message is bounded by its reserve (I29). Test
  `deferred_messages_take_no_place_in_the_queue`.
- **I39.** The order slots of a bridge that are out are the orders below its order
  limit that the hub has not taken (`OrderLimit` less `NextOrder`, `order_slots`).
  For each, the hub keeps a place in the bridge's queue and a reserve in the bridge's
  account. The hub raises the limit only when it queues a message (`enqueue`,
  `raise_order_limit`, `grantable`): by at most what is missing of `MaxOrderSlots`,
  and only as far as places and reserves are free. A slot is used when the hub takes
  its order or root skips it: `NextOrder` rises. So an order below the limit always
  has room for its answer: `Rails.execute` settles or refunds it, and does not fail
  for lack of room (`take_order`). `do_try_state` checks the places and the reserves.
  Tests `an_order_that_used_a_slot_always_has_its_answer_paid_for`,
  `the_hub_gives_slots_only_as_far_as_it_has_room_for_their_answers`,
  `the_order_limit_goes_to_the_portal_with_the_hubs_payments` and
  `slots_keep_places_in_the_queue_for_their_answers`. The random test keeps its own
  count of the slots and checks on each of 12,000 steps that the hub agrees, and that
  an order on a slot is always taken.
- **I45.** The order slots of a bridge that are out are fewer than the places of its
  queue, so an empty queue always has a place for a message of the order limit.
  `Rails.set_max_order_slots` refuses a number that is not below `MaxOutbox`, the hub
  raises the limit by at most what is missing of that number, and `do_try_state`
  checks both. Test
  `the_slots_never_take_the_place_that_a_message_of_the_limit_needs`.
- **I47.** The reserve of a bridge is never zero (`Rails.set_message_reserve`, error
  `ZeroReserve`; `do_try_state` checks it). So every message that has not left, in
  line or deferred, has TAO behind it in the bridge's account, and that bounds
  their number. And a message of the order limit always costs who asks for it at
  least the reserve. Test `a_bridge_takes_no_order_before_its_reserve_is_set`.
- **I42.** The order limit of a bridge never falls, and every message of the bridge
  that carries a limit carries the bridge's limit at the time it was queued: none is
  above the bridge's limit now. A message of the limit alone is queued only if a slot
  is out. Whoever asks for it pays the bridge's ceiling into the bridge's account
  (`grant_slots`): the most that the hub pays the transport for one message. So such
  a message never costs the account more than it brought. Tests
  `the_order_limit_never_falls`,
  `a_message_of_the_limit_alone_costs_the_bridges_account_nothing` and
  `a_limit_that_does_not_arrive_is_sent_again_and_gives_no_slot_twice`. The random
  test checks on each step that no limit fell, that no waiting message carries more
  than the bridge's limit, and that the message queued in that step carries exactly
  it.
- **I41.** Only the gateway and the admin defer a message that became the head of its
  queue less than `StaleAfter` blocks ago. After that anyone can (`HeadSince`,
  `defer_outbound`). The time starts again for each new head. Test
  `anyone_defers_a_message_that_stays_at_the_head_of_its_queue`.
- **I14.** The alpha that a sale takes from a vault is never more than the vault
  holds, and both share formulas round against the trader (`alpha_for_shares`,
  `shares_for_alpha`).

### 6.4 Index hotkey and credits (`pallets/subtensor`)

- **I15.** An index hotkey has no key. Its account is derived from the pallet id, a
  tag and the netuid, and it is recognised without a storage read
  (`index_hotkey_netuid`).
- **I16.** Nobody can register an index hotkey, swap a hotkey to it, or set it as a
  child. Its take is zero whatever storage holds.
- **I17.** Only an index hotkey can have more than 5 children, and at most 8. Each
  child gets at most 25%.
- **I18.** The children of an index hotkey are a pure function of the subnet's last
  epoch: validator permits, dividends, childkey takes and parent counts.
- **I19.** The gamma of a bridged payment is never more than the dollars of TAO paid,
  at the lower of the oracle price and the price cap that the hub passes
  (`do_spend_tao_at_service`).
- **I43.** The idle step that refreshes index hotkeys reads nothing unless what is left
  of the block covers the step at its worst, in execution time and in storage proof,
  and it reports a weight with both parts (`process_index_refresh`,
  `index_refresh_weight`, `index_scan_weight`). The step refreshes one index a block
  at most. Each weight has a benchmark (`refresh_index`, `index_refresh_scan`). The
  reference machine has not measured these two yet (risk 1). Measured or not, each
  weight is at least
  the step's own bound, which the code states: the reads and writes by count
  (`INDEX_REFRESH_READS`, `INDEX_REFRESH_WRITES`, `INDEX_SCAN_READS`), and a storage
  proof of every value that the step reads at its largest, with the trie path of each
  read (`INDEX_REFRESH_PROOF_BOUND`, `INDEX_SCAN_PROOF_BOUND`). The step takes the
  higher of the two, so a measured weight cannot take it below the bound. Tests
  `idle_starts_only_if_the_worst_case_fits_in_time_and_in_proof`,
  `the_proof_bounds_of_the_idle_step_cover_every_value_at_its_largest`, and the two
  benchmarks as tests.
- **I44.** The worst case of the step is the worst in every state of the chain, and
  the bound and the benchmark are that case. Two values that the rule reads have no
  limit in storage. The results of the epoch have one entry for each UID: the bound
  and the benchmark take 65,535, the most that the count of a subnet's UIDs can say,
  and not the 2,500 that the chain's rules allow now. The lists of parents are
  invariant I46. The rule reads the same storage for a candidate whether its list of
  parents has room or not, so one state costs the most in reads and in bytes: 32
  candidates, 24 of them with the longest list that the index reads, and 8 children
  that are all replaced.
- **I46.** An index hotkey reads no list of parents of more than 256 entries
  (`MAX_LEGACY_PARENTS`). A list holds 100 entries at most, and no call makes a list
  longer (`persist_child_parent_relations`). A list that was stored before that
  limit can hold more: testnet has 145 of them, the longest with 129 entries (block
  8,545,647); mainnet has none, and the longest of its 1,529 lists has 61 entries
  (block 9,607,166). To read only the length of a list does not bound the work: the
  chain loads the whole value. So the chain reads every list once and records the
  longest length (`LongestParentKeys`). The runtime upgrade only starts that
  measurement (`kickoff_measure_longest_parent_keys`). The idle time of the blocks
  that follow carries it out (`continue_measure_longest_parent_keys`), and a pass
  keeps its place for the next block. A pass cannot know how long a list is before
  it reads it. So it reads a list only while the block has room for the largest
  list that storage can hold (`sp_core::MAX_POSSIBLE_ALLOCATION`, 32 MiB: the
  runtime writes a value from one allocation), and then charges the list for the
  bytes that it has. A pass never uses more than its limit. The genesis of a new chain,
  which has no list, records zero. No index opens while the length is above 256 or
  while there is no record (`do_open_index`, error `ParentKeysTooLong`), and the
  idle step reads no list either (`process_index_refresh`). No list above the limit
  grows, so the record stays an upper bound; `try_state` compares it with every
  list (`check_parent_keys_bound`). Tests
  `the_upgrade_starts_the_measurement_and_reads_no_list`,
  `the_measurement_runs_in_parts_and_ends_with_the_longest_list`,
  `a_pass_without_room_for_one_list_changes_nothing`,
  `lists_that_change_between_passes_do_not_stop_the_measurement`,
  `a_list_from_before_the_limit_keeps_a_pass_within_its_limit`,
  `no_index_opens_before_the_lists_of_parents_are_measured`,
  `a_validator_with_a_list_of_parents_from_before_the_limit_has_no_room`,
  `no_index_opens_on_a_chain_with_a_list_of_parents_that_it_cannot_read`,
  `the_idle_step_reads_no_list_of_parents_on_a_chain_with_one_that_it_cannot_read`,
  `try_state_checks_what_the_weight_of_a_refresh_rests_on`, and
  `a_child_of_the_index_keeps_its_place_when_its_list_of_parents_is_full`.

### 6.5 Contracts (`contracts/evm`)

- **I20.** The portal carries out each answer at most once (`_processed`), whatever
  the transport or its security module does.
- **I21.** The portal obeys only the Mailbox, and only messages whose origin is the
  hub's domain and whose sender is the gateway.
- **I22.** The portal holds no stablecoin and no tokens. Invariant test
  `invariant_ThePortalHoldsNothing`. It holds coin of the chain to pay the
  transport's charge for its orders. That coin leaves only to the transport, as the
  charge of an order, or to where the owner sends it (`withdrawTransportFunds`).
- **I23.** Canonical tokens are minted only by the portal that created them. A token
  is burned only by its holder, in `sell`.
- **I24.** The vault releases only on the portal's call, at most its allowance, and
  never while paused. A deposit counts what arrived by the change of the vault's
  balance, and `deposit` and `release` cannot be entered again while one runs.
- **I31.** The portal owes each address the stablecoin that the hub told it to pay,
  less what the vault released to that address (`owed`). `totalOwed` is the sum. The
  portal lowers the debt before it calls the vault, and a release that fails reverts
  the whole call (`_pay`). The vault holds at least what is owed. Invariant tests
  `invariant_WhatIsOwedIsOwedToSomeone` and `invariant_TheVaultCoversEveryDollarOwed`,
  and the fuzz test `testFuzz_APaymentInPartsAddsUpToThePayment`.
- **I32.** For each message, the gateway reads the transport's charge, has the hub
  hand it that charge up to the hub's limit, takes the rest from the caller, and pays
  the transport, in one transaction (`_charge`, `_handOver`). It spends nothing else:
  it ends each transaction with what it began with, and TAO that is sent to it stays
  there. (The hub rounds a charge up to its own unit, so less than one rao for a
  message can stay in the gateway: risk 8.) If the hub and the caller do not cover
  the charge, nothing is paid: `flush` defers the message, and `send` reverts. Fuzz
  test `testFuzz_TheGatewayPaysOnExactlyWhatItIsHanded`, and
  `test_ACallerThatComesBackInWithItsChangeSpendsOnlyItsOwn` for a caller that
  enters the gateway again when its change arrives.
- **I33.** No contract catches a failed call. A transaction that has too little gas,
  or whose payment is refused, fails as a whole. So a caller that estimates gas gets
  a true estimate, no order or payment is half done, and no caller can make a step
  fail by its choice of gas. Where a step may wait without a fault, the code decides
  it and records it: a message that is not paid for is deferred (`MessageDeferred`),
  and a payment above the vault's allowance leaves a debt (`owed`).
- **I36.** The gateway settles an order whatever the transport does on the way out.
  `handle` calls the hub's `execute` and makes no call to the transport. Tests
  `test_AnOrderSettlesAndItsAnswerWaitsForAFlush` and
  `test_AnOrderSettlesWhateverTheTransportDoesOnTheWayOut`.
- **I40.** The portal takes an order only while it holds an order slot: while the
  order's nonce is below the portal's order limit (`_send`, `orderLimit`,
  `orderSlots`). The portal's limit is the highest limit that a message of the hub
  has brought it (`_raiseOrderLimit`): a message raises it or changes nothing. The
  hub's limit never falls, and no message carries more than it (I42). So the portal's
  limit is at most the hub's, in whatever order the messages arrive, and however
  often a limit is sent: every slot at the portal, and every order on its way to the
  hub, is a slot that the hub counts as out (I39). The portal never takes an order
  that the hub has not promised to answer, and no slot counts twice. Without a slot a
  deposit or a sale reverts, and the payer keeps the funds. Tests in
  `PortalSlotsTest`, with a fuzz test of limits in any order. The invariant test has
  a model of the hub that loses messages and sends its limit at any time:
  `invariant_ThePortalHoldsOnlySlotsThatTheHubCounts`,
  `invariant_ThePortalsLimitIsTheHighestThatArrived` and
  `invariant_TheNewestLimitRestoresEverySlot`. The e2e uses up the slots of a real
  portal, and has a real portal that cannot carry out the messages with its limit.
- **I37.** The spoke takes the hub's messages in any order. Each is carried out once
  (I20). A payment of an alpha token reverts until the token exists, and the
  transport delivers it again. An alpha token keeps the rate of the newest message
  that reported one (`rateNonce`), and counts new tokens at the rate that came with
  them. Test `test_AnOlderReportThatArrivesLateDoesNotReplaceANewerOne`. The
  invariant tests deliver the hub's messages in a random order.
- **I25.** The supply of each canonical token equals what the hub counted, less burns
  that the hub has not read, plus mints that the portal has not carried out.
  Invariant test `invariant_TokensMatchTheHubsSupply`.
- **I27.** Nothing is ordered for the zero address. The portal refuses the order
  before it takes funds (`Wire.check`). The hub refuses it too and refunds the payer
  (`ensure_payable`).
- **I28.** A payout of the stablecoin is a whole number of the stablecoin's units, is
  not zero, and is at least the order's minimum (`payable_stable`).
- **I26.** An order has exactly one encoding. The hub decodes strictly: wrong length,
  a nonzero unused field or a value that does not fit its type is refused. Golden
  vectors are shared by `precompiles/src/rails_wire.rs` and
  `contracts/evm/test/Wire.t.sol`.
- **I74.** A portal puts its label before the name and the symbol of every token that
  it creates, and nothing changes the label after the portal is initialized. The
  canonical deployment has no label: canonical TAO is "Bittensor" (`TAO`), and an
  alpha token and a basket's token have the names that the hub gave. The label is not
  part of a token's address. Tests `LabelledTokensTest` and
  `test_CanonicalTaoIsBittensorsTaoWithNineDecimals`.

### 6.6 The limits of a chain (`pallets/rails/src/limits.rs`, `Portal`)

- **I48.** The hub counts every message against the limits of its chain before the
  message changes state: the limit of one message, the window of the chain, and the
  window of each subnet and each basket that the message names (`count`, `Carried`).
  An order counts on the way in, and also on the way out if the hub pays on the spoke
  for it. A payment from Bittensor counts on the way out. A refund counts as nothing,
  and an order that is refunded leaves every window as it was: the count is in the
  storage layer of the route. A round trip through tUSD nets: a deposit of the
  stablecoin for tUSD on Bittensor first takes back what exits of tUSD to the
  stablecoin counted on the chain's way out, and such an exit what such deposits
  counted on the way in, and each counts only the rest (`count_netted`,
  `RoundTripWindows`). No leg takes back what another route used: a sale of a token
  or a payment of one counts gross. Every message also counts in full in the chain's
  gross window of its direction, `GROSS_HOURLY_FACTOR` (3) times the hourly rate,
  which netting never lowers (`GrossWindows`); `bridge_limit_available` reports the
  lesser of the two. Tests
  `a_round_trip_through_tusd_nets_in_the_chain_windows`,
  `a_netted_exit_does_not_take_back_what_a_token_sale_brought`,
  `round_trips_pay_out_at_most_three_times_the_hourly_rate_in_an_hour`,
  `a_higher_rate_lets_no_leg_take_back_what_other_routes_used`,
  `no_message_carries_more_than_the_limit_of_one_message`,
  `a_window_admits_its_rate_and_gives_it_back_over_an_hour`,
  `each_direction_has_its_own_window`,
  `an_order_that_is_refunded_uses_no_window_and_its_refund_none`,
  `each_subnet_has_its_own_window_on_a_chain`,
  `an_order_counts_for_the_subnet_that_it_sells_and_the_one_that_it_buys` and
  `the_limits_of_the_chain_bound_each_basket`.
- **I49.** A window admits at most its rate in one period, plus what refilled. When a
  rate changes, the window keeps what it admitted and gives it back at the slower of
  the two rates until its next message (`RateWindow::under_new_terms`). So a lower
  rate holds from the block that sets it. The portal's windows are the same
  algorithm (`RateLimit.consumeUnder`), and the two sides share test vectors. Tests
  `a_lower_limit_holds_from_the_block_that_sets_it`, the property tests of
  `RateWindow` in `common/src/rails.rs`,
  `testFuzz_ChangingTermsNeverAdmitMoreThanTheHighestRate` and
  `testFuzz_NoHourTakesInMoreThanTheRate`.
- **I50.** The hub counts dollars conservatively: the stablecoin and tUSD at their
  face, and TAO at the higher of the pool's time-weighted price and the oracle's
  price (`dollars_of_tao`). Test
  `tao_counts_at_the_higher_of_the_pools_price_over_time_and_the_oracles`.
- **I51.** A deposit is at least the least deposit of its chain, and it never takes
  what the chain's portals hold for the hub above the escrow cap
  (`ensure_deposit_fits`). The portals of one chain share the chain's limits. Tests
  `a_deposit_is_no_less_than_the_least_of_one_deposit`,
  `the_portals_of_a_chain_hold_no_more_than_the_escrow_cap` and
  `the_portals_of_one_chain_share_its_limits`.
- **I52.** Only root sets the limits of a chain or the rate of a subnet. Each change
  raises the chain's version and queues a message for every portal of the chain. If
  a portal's queue has no room, the limits still hold on the hub, and anyone has the
  hub send them again. Tests `only_the_admin_sets_limits`,
  `a_change_of_the_limits_goes_to_every_portal_of_the_chain`,
  `the_limits_hold_on_the_hub_when_a_portals_queue_has_no_room` and
  `anyone_has_the_hub_send_a_portal_its_limits_again`.
- **I53.** The portal keeps the limits with the highest version that arrived, and
  applies no limit above its ceiling, whatever the hub sent (`limits`,
  `netuidHourly`). Only the owner moves the ceiling, and a lower ceiling holds at
  once. Tests `test_TheHubSetsTheLimitsAndThePortalKeepsTheNewest`,
  `test_NoLimitOfTheHubIsAboveTheCeiling`,
  `test_OnlyTheOwnerMovesTheCeilingAndAfterTheDelay` and
  `test_ALowerCeilingHoldsAtOnce`.
- **I54.** The portal refuses a deposit that does not fit before the vault takes the
  stablecoin. A deposit that finds no order slot uses no window and no escrow. A
  deposit that the hub refunds gives back what it used of the portal's windows, and
  never more than is in use. The portal pays out no more of the stablecoin than it
  counts in escrow. Tests `test_ADepositBelowTheLeastOrAboveTheMostIsNotTaken`,
  `test_ADepositThatFindsNoSlotUsesNoRateAndNoEscrow`,
  `test_ARefundGivesBackWhatTheDepositUsed`,
  `test_ARefundNeverGivesBackMoreThanIsInUse` and
  `test_ThePortalPaysOutNoMoreThanIsInEscrow`.

### 6.7 Credits for a payer on another chain

- **I55.** A deposit for credits becomes credit in one dispatch, or nothing changes
  and it is refunded. After the dispatch no gamma rests in a deposit or in a balance
  on the subnet. Tests `a_deposit_becomes_credit_at_the_service_in_one_step`,
  `a_deposit_that_cannot_become_credit_is_undone_and_refunded`, and on the production
  runtime `a_deposit_becomes_credit_for_the_address_in_one_dispatch` and
  `a_deposit_that_cannot_become_credit_changes_nothing_and_is_refunded`, which runs
  each reason for a refund.
- **I56.** The payer of such a credit is the chain and the address:
  `Payer::Evm { chain_id, address }`. The chain id is that of the bridge's route, and
  it is in the storage key and in the event. A bridge of a chain that has no such
  addresses buys no credits. Tests `credit_is_for_an_address_on_the_chain_of_the_deposit`,
  `credit_through_a_chain_without_addresses_is_refunded` and
  `the_same_address_on_two_chains_is_two_payers`.
- **I57.** A spend by a hotkey writes `GammaSpent` and `GammaSpentByPayer`, and emits
  `GammaSpentV2` and `GammaSpent`. A spend that fails writes and emits nothing. A
  spend through a bridge writes `GammaSpentByPayer` and emits `GammaSpentV2` only.
  What a hotkey is charged for mining (the burn of a registration or of a commitment)
  is on record as a spend by that hotkey at the protocol's mining account. Nobody can
  pay at that account. Tests `a_hotkeys_spend_is_on_record_by_hotkey_and_by_payer`,
  `a_charge_for_mining_is_on_record_by_hotkey_and_by_payer`,
  `charges_for_mining_before_the_upgrade_are_copied_to_the_payer_totals`,
  `the_mining_account_is_no_service_to_pay_at`,
  `a_hotkeys_spend_that_fails_is_on_record_nowhere` and
  `totals_grow_per_payer_and_service`.
- **I58.** A paused hub takes no order, so it queues no credit and no refund. The
  order stays with the transport. After root resumes, the hub settles it, or refunds
  it if its deadline has passed. While the hub is paused, only root's own calls queue
  a message: a change of the limits and a registration of a token. Nobody else has the
  hub send its limits (`send_bridge_limits`), and nobody harvests or rebalances a
  basket. Tests `a_paused_hub_takes_no_deposit_and_sends_no_refund`,
  `anyone_has_the_hub_send_a_portal_its_limits_again` and
  `a_paused_hub_harvests_and_rebalances_no_basket`.
- **I59.** Lock-and-mint does nothing. The call `Rails.bridge_lock_gamma` fails, the
  hub queues no message of kind 6, the portal refuses one, and nothing is in
  `BridgeEscrow`. Tests `lock_and_mint_is_reserved_and_does_nothing`,
  `the_reserved_mint_of_wrapped_gamma_has_its_kind` and
  `test_TheMessageOfWrappedGammaIsReservedAndRefused`.

### 6.8 Validator baskets (`pallets/rails/src/baskets.rs`)

- **I60.** The shares of a basket equal the sum of the basket tokens that the hub let
  the spokes mint (`BasketSupply`). The hub takes a burn only up to what it counted
  for that spoke. `do_try_state`; test
  `shares_sell_for_tao_for_tusd_and_for_the_stablecoin`.
- **I61.** The hub measures what a basket holds before and after each step: the stake
  at the validators of its list, and the TAO in its account above the existential
  deposit (`basket_holdings`). A purchase mints shares for exactly what the basket
  holds more. A sale is paid exactly what its shares are worth, from what is idle
  first, and what an unstake frees beyond that stays with the basket. Both share
  formulas round against the trader. Tests
  `a_purchase_is_staked_by_the_weights_and_mints_shares`,
  `a_small_sale_is_unstaked_where_the_most_is_staked`,
  `what_an_unstake_frees_beyond_the_sale_stays_with_the_basket`, and against the real
  staking pallet `an_unstake_on_root_that_leaves_a_small_nomination_takes_it_too` and
  `the_vault_stakes_on_root_one_for_one_and_takes_it_back`.
- **I62.** What a harvest adds enters the index evenly over one basket period: a share
  is worth no more at the block of a harvest than before it. What is locked is never
  more than the basket holds (`basket_locked`, `do_try_state`). Test
  `what_the_stake_earns_enters_the_index_over_one_basket_period`.
- **I63.** A basket whose validators hold less than the hub left there (`booked`), by
  more than one part in 10,000 (`BASKET_STAKE_TOLERANCE`), takes no order, harvest or
  rebalance (`sound_holdings`, error `BasketImpaired`). It trades again when the list
  that is in force names validators that hold that much: root's list names the new
  hotkey in the place of the old one, so a basket with eight validators recovers too
  (I64). The tolerance is for the
  staking pallet's rounding: it keeps the stake at a validator in shares, so a
  position can read a few rao lower after other accounts staked or unstaked there,
  and an unstake can free a rao less than it was asked for. A sale is then paid that
  much less, and a shortfall above the tolerance fails the sale. Tests
  `a_basket_follows_its_validator_to_a_new_hotkey`,
  `a_new_validator_at_the_uid_of_one_that_left_gets_its_own_basket` and
  `the_rounding_of_the_staking_pallet_does_not_stop_a_basket`.
- **I64.** A basket's list has one to eight validators, each once, with weights that
  add up to one and are each within the validator's largest share
  (`ensure_well_formed_weights`, `do_try_state`). Since runtime 606 no call sets a new
  list: the hub opens each basket with one validator. A validator leaves the list when
  it has weight zero and holds nothing. What the
  basket earned at a validator that left, and did not claim, is still claimed: a
  harvest takes any validator, and at one that is not in the list the hub unstakes
  what the basket has there to the basket's account, where it counts
  (`do_harvest_basket`). Tests `only_the_admin_sets_the_terms_of_the_baskets`,
  `a_validator_that_leaves_takes_no_stake_with_it`,
  `what_a_basket_earned_at_a_validator_that_left_is_harvested` and
  `a_harvest_whose_claim_fails_changes_nothing`.
- **I65.** A basket's weights are those it opened with; no call changes them. A basket is rebalanced at most once in
  `BasketPeriod` blocks. A rebalance that would lose more than 0.5% of what it moves
  changes nothing. Tests `anyone_rebalances_a_basket_once_in_a_basket_period` and
  `a_rebalance_that_loses_more_than_the_limit_changes_nothing`.
- **I66.** No purchase and no rebalance stakes more at a validator than its caps
  allow, and none stakes at a validator of weight zero. A plan moves exactly what it
  is given: a purchase stakes all of its TAO or is refused, and a sale unstakes its
  TAO or less than the least stake more (`plan_purchase`, `plan_redemption`,
  `plan_rebalance`). Tests `the_caps_of_a_validator_bound_what_is_staked_there`,
  `the_largest_share_of_a_validator_bounds_what_is_staked_there`, and
  `the_plans_move_exactly_what_they_are_given_within_the_caps`: 3,000 random baskets.
- **I67.** A basket holds no more than its cap after a purchase, and the tokens of one
  basket on one chain are worth no more dollars than the chain's cap for a basket
  after a purchase. Tests `a_basket_holds_no_more_than_its_cap` and
  `the_limits_of_the_chain_bound_each_basket`.
- **I68.** The portal mints a basket token only on a credit of the hub, creates it
  only on the hub's message, and a holder alone burns it, in `sell`. A deposit for a
  basket uses the basket's hourly window on the portal, and a refund gives that
  back. Tests in `BasketTest` and `test_EachBasketHasItsOwnHourlyRate`.
- **I69.** The hub takes only the routes that its benchmarks measure. A basket is
  bought with the stablecoin or TAO and sold for the stablecoin, TAO or tUSD. An order
  that trades a basket for an alpha token, for credits or for another basket, or an
  alpha token for a basket, is refunded (`InvalidRoute`), and the portal refuses it
  before it burns a token (`NoSuchRoute`). Tests
  `a_basket_is_not_traded_for_an_alpha_token_for_credits_or_for_another_basket` and
  `test_SharesAreNotTradedForATokenOrForCredits`.
- **I70.** No account but the hub's own adds a hotkey to the list of the hotkeys that
  an account of the hub stakes at (`StakingHotkeys`). The staking pallet knows an
  account of the hub as one of the protocol's accounts (`is_system_account`).
  - It refuses every transfer of stake to such an account, also at a hotkey of its list
    or one that the account owns (`validate_stake_transition`, error
    `CannotUseSystemAccount`). The list refuses a new hotkey too
    (`ensure_third_party_staking_hotkeys_can_grow`).
  - It refuses every swap of a coldkey into such an account
    (`check_coldkey_swap_destination`, error `CannotUseSystemAccount`). A swap hands
    over the hotkeys and the subnets that the source owns, and what those earn is
    staked for their owner with no check.
  - The list of the account of a basket grows no further than 64 hotkeys
    (`BASKET_MAX_STAKING_HOTKEYS`, `max_staking_hotkeys`), by the account's own
    stakes and claims. The staking pallet knows such an account by the bytes after
    the pallet id (`is_basket_account`). Every other coldkey has 256, the vault of a
    subnet too: it stakes at one hotkey.

  The hub's pallet id is the one that the staking pallet knows (`integrity_test`).
  Tests `no_other_account_adds_a_staking_hotkey_to_an_account_of_the_hub`,
  `no_coldkey_is_swapped_into_an_account_of_the_hub`,
  `an_account_of_the_hub_takes_no_stake_at_a_hotkey_that_it_was_given`,
  `the_account_of_a_basket_stakes_at_no_more_hotkeys_than_its_cap`,
  `an_account_of_the_hub_is_told_by_its_first_bytes`, and on the production runtime
  `no_other_account_adds_a_staking_hotkey_to_a_vault_of_the_hub`.
- **I71.** The weight of a call covers what its unstakes read of the vault's list of
  hotkeys: 14 reads for each hotkey of the list and each unstake. An unstake of a
  basket's account counts twice: the account is a nominator at its validators, and
  an unstake that leaves less than the smallest nomination unstakes that rest too.
  - `Rails.execute` adds one unstake for the vault of an alpha token, which owns its
    index hotkey, and eight for a basket (`unstake_walks`), for the list as it is.
    The gateway's call is weighed when it runs.
  - `Rails.rebalance_basket` declares 22 unstakes, for a list 16 hotkeys longer than
    it is when the call is weighed but no longer than the 64 of I70, and 16 stakes or
    unstakes beyond the moves of its benchmark (`rebalance_weight`). A call in a
    batch is weighed before the batch runs: a purchase before it and the rebalance
    itself can each add eight hotkeys. The call is charged for the stakes and
    unstakes that it did, each with the list as it was then.
  - `Rails.harvest_basket` declares the claim and, for a validator that is not in the
    list, one unstake of the longest list that the account can come to have: 64
    hotkeys (`sweep_weight_bound`). Calls before it in a batch can make the list
    longer, and this bound holds whatever they do. The call is charged for the list
    as it is, and for no unstake when the validator is in the list.
  - A purchase of a basket from Bittensor has the weight of the order that stakes at
    eight validators.
  - Each of these fits in a block at its worst. A call that declares more than one
    extrinsic may have, 2.60 seconds of execution on this runtime, never enters a
    block. A harvest at a validator whose fund is the largest that one claim handles
    declares 2.53 seconds. A rebalance declares 1.06 seconds for the longest list,
    and 0.44 seconds for a list of 8. A sale of a basket with the longest list costs
    the gateway 9.5 million gas, an eighth of a block, and 1.6 million for a list
    of 8.

  Tests `the_weight_of_what_unstakes_covers_the_vaults_list_of_hotkeys`,
  `the_weight_of_an_unstake_follows_the_vaults_list_of_hotkeys`,
  and on
  the production runtime `the_heaviest_calls_of_a_basket_fit_in_a_block` and
  `a_deposit_buys_a_validator_basket_and_its_shares_sell_within_the_gas_limit`.
- **I72.** A basket opens only at an account that stakes nowhere and owns no hotkey
  (`is_unused`, error `BasketAccountInUse`). Tests
  `a_basket_opens_only_at_an_account_that_stakes_nowhere` and
  `an_account_is_unused_while_it_stakes_nowhere_and_owns_no_hotkey`.
- **I73.** A harvest at a validator of a basket's list that uses up what the basket
  earned there brings at least `MinHarvest` (0.1 TAO on the runtime). A claim that
  would bring less fails with `HarvestTooSmall` and changes nothing: the claim is
  undone with it (`claim_for_basket`). The reason is in risk 62: a claim of the
  staking pallet uses up all that the basket earned at the validator, and a small
  claim pays for a small part of it. The staking pallet says whether it carried a
  claim out (`RootClaim::used_up`, from its record `BasketClaimed`). It carries none
  out that is below its own least: such a claim uses up nothing, and the harvest
  succeeds with nothing. So the hub does not judge by what a claim brought alone: a
  claim that the pallet carries out for nothing is refused too. At a validator that
  left the list the basket earns no more, so the rule does not hold there. A harvest of
  the TAO vault (`do_harvest_tao`) follows the same rule, unless the vault has nothing
  staked and so earns no more. On idle the hub tries a refused one again after one
  harvest period. Tests
  `a_harvest_brings_at_least_the_least_or_changes_nothing`,
  `a_harvest_of_the_vault_brings_at_least_the_least_or_changes_nothing`, on the real
  staking pallet `a_claim_says_whether_it_used_up_what_the_vault_earned`, and on the
  production runtime `the_least_harvest_is_far_above_what_a_claim_leaves_unsold` and
  `a_small_harvest_of_canonical_tao_leaves_nothing_to_other_stakers`.

## 7. Known risks and accepted trade-offs

1. **Not every weight is measured.** The reference machine measured the hub and the
   pool on 3 December 2026 (run 47049306653 of the `run-benchmarks` workflow, for
   commit `a2db0a7be`). Their `weights.rs` say which values are the measurement and
   which are the allowance from before, where the workflow kept it: each kept value
   counts the storage accesses that the run counted and is above what the run
   measured. That run measures every pallet of the runtime. It ran out of its three
   hours in the subtensor pallet, before it reached two things of this work:
   - `pallets/tusd/src/weights.rs` holds placeholders: a transfer of tUSD and the
     admin's calls on a bridge. What an order does in the tUSD pallet is in the
     hub's measured weights.
   - The idle step for index hotkeys has two benchmarks in the subtensor pallet
     (I43), not measured.

   Both must be measured on reference hardware before a release. A run of the
   workflow for these benchmarks alone takes minutes: a maintainer starts it by hand
   (`workflow_dispatch`, with the pallets and the benchmark names). The hub and the
   pool must be measured again after a change to a call, or to what a call does in
   the staking pallet. Risk 60 says what changed after the run.

   The benchmarks are complete. `Rails.execute` has nine, one for each route that
   can be the heaviest, one of them a refund after a failed route, and
   `Rails.bridge_out` has two. They run on the production runtime through the
   staking pallet, and the weight of each call is the highest of its benchmarks.
   `Rails.open_market` adds `RailsStaking::open_index_weight`. Until reference
   hardware measures the two benchmarks of the idle step, a measured call that does
   more work stands in for each, for the execution time (a registration, and the
   call that schedules children). That is the pallet's way for a weight that is not
   measured yet. The
   step never takes less than its own bound of accesses and proof: the code takes
   the higher of the bound and the benchmark's weight, before the measurement and
   after it. A benchmark measures one state, with the trie of a small chain, and the
   bound holds in every state. A weight that is too high cannot stall the chain: the
   step is skipped when it does not fit. The benchmark of the worst case is the worst
   case in every state of the chain (I44, I46). A weight that is too
   low matters most where an account without rights can make the hub run a route.
   There are two such places. `Rails.bridge_out` is a signed call. The `quote`
   function of the precompile runs the route of an order and undoes it. It charges
   its caller the weight of `Rails.execute`, as gas, and it does a part of what that
   call does: the same route, with the answer that the route queues, and no receipt.
   If a weight is below the real cost of a route, a caller can fill a block with
   such calls and use more of it than the caller pays for. Both stop before the
   route for a bridge that root has not added and enabled (`ensure_bridge_enabled`),
   and `Rails.execute` takes only the gateway, which root sets. So no weight of the
   hub carries a route before root's first step. Three allowances from before the
   run were below what the run then measured: a sale of a basket, a rebalance and a
   harvest. They are the measured values now.
2. **Liveness depends on keepers.** A relayer must deliver messages. A keeper must call
   `Gateway.flush`: no message leaves the hub without that call, and that includes the
   answer to an order. Nobody is paid to be a keeper. The call costs gas only, anyone
   can make it, and `btcli bridge flush` does. Funds are safe while messages wait: the
   hub holds each message with its reserve. The protocol pays for the transport: the
   operator has to keep the message account of each bridge on the hub funded, and the
   relayers' accounts on both chains, and the coin at the portal
   ([operate the bridge](docs/guides/bridge-operations.mdx)). If the operator does
   not, the account runs low. Then the bridge takes no new order until someone pays
   in. Orders that wait keep their funds locked on the spoke. Messages
   that the hub holds already can still leave. The gateway takes a queue in order. A
   message that the transport refuses holds the ones behind it in the same queue,
   until the transport takes it or root defers it. It holds no message of another
   bridge. A caller of the gateway cannot defer it at once: a caller chooses the gas,
   and with too little gas any hand-over fails, so the gateway cannot take a failure
   as proof. The hub goes by time: after 300 blocks at the head, anyone defers the
   message (I41). A keeper raises the alert and does it (section 11). A message that
   is not paid for holds nothing: it is deferred.
3. **Head-of-line blocking.** The hub takes the orders of a bridge in sequence. An order
   that the gateway cannot decode blocks the orders behind it until root skips it. The
   payer's funds of a skipped order stay on the spoke, and the owner has to return them
   by governance. A portal that follows `Wire.sol` cannot produce such an order.
4. **A payment of USDC can arrive in parts.** The vault releases a limited amount in a
   period. A payment above what is left of that amount is paid in part, and the rest is
   on record in the portal (`owed`). Someone must call `Portal.claim` for the rest,
   after the allowance refilled: the payee, or anyone else. The swap page and
   `btcli bridge claim` do this. Set the limit above the largest sale that should pass in one
   payment.
5. **Refunds use the release limit too.** Many large refunds can use the allowance that
   sales need. Then sales are paid in parts. While debts are on record, the allowance
   goes to the payee whose `claim` comes first: there is no queue. All debts are paid in
   the end, at the rate of the limit. A release period of zero turns the limit into a
   cap for each release, with no limit on the rate: do not set it.
6. **A recipient that cannot receive.** The zero address is refused. Other addresses are
   not checked. If the stablecoin's issuer blocks the payee, the release reverts each
   time the transport tries the answer, and `claim` reverts for a debt that is on
   record. Other payments go on: the portal carries answers out in any order. The hub
   has settled the order, so the stablecoin stays in the vault until the block ends or
   the owner acts.
7. **The reserve and the ceiling are root's to set.** The reserve cannot be zero (I47),
   but it can be small. A deferred message costs the account that made it one reserve,
   so a reserve far below the transport's charge makes messages cheap to leave
   behind. With a reserve below the
   transport's charge, every message needs TAO to spare from the account of its bridge.
   With a ceiling below the charge, the messages of the bridge are deferred until
   someone pays the difference with `Gateway.send`, the charge falls, or root raises
   the ceiling. With a reserve far above the charge, the account must hold more TAO for
   the same messages, and an exit pays more.
8. **TAO that is sent to the gateway contract stays there.** It pays for no message, and
   it cannot be taken out in version 1. The same holds for what is left in the message
   account of a bridge that is retired. Pay in only with `Rails.fund_messages`. The
   message account of each bridge and the gateway's account keep the chain's existential
   deposit, 500 rao. The hub counts in rao and rounds a charge up, and the EVM pays in
   wei: a charge that is not a whole number of rao leaves less than one rao in the
   gateway.
9. **The gateway reports the charge.** The hub hands the gateway the amount that the
   gateway contract names, up to the hub's limit for the message. The contract reads it
   from the transport in the same call in which it pays. A gateway that is upgraded with
   wrong code could name the limit for each message that has not left and keep the
   difference. The bound is one ceiling for each such message, and never more than the
   accounts of the bridges hold.
10. **A debt on record outlives a pause.** If the security module on a spoke accepts a
    forged answer, the portal can record a debt to the forger that is larger than the
    vault's allowance. The vault's limit still bounds what leaves in a period, and the
    guardian can stop the releases. But the debt stays on record, and `claim` would pay
    it when the releases resume. The portal has no call that removes a debt. So before
    the owner resumes the vault after such a fault, the owner must upgrade the portal to
    clear the forged debts. Both steps go through the 48-hour timelock.
11. **The queue of a bridge has 1,024 places.** The order slots that are out keep
    theirs. A person can fill the rest with small exits, or with messages of the
    order limit alone. Each exit pays the reserve for its own message, and each
    message of the limit pays the ceiling. While those places are full the bridge
    takes no exit and gives no new slot. Orders that used a slot still have their
    places. Anyone empties
    the queue with `Gateway.flush`, for gas only: each message leaves, or is deferred.
    Deferred messages take no place in the queue. Their number has no limit of its
    own. The bound is the TAO in the account of the bridge, which holds one reserve
    for each. The queues of other bridges are not touched.
12. **An exit pays the reserve, not the charge.** The hub cannot know what the transport
    will charge when the exit is made. An exit pays the reserve of its bridge into the
    bridge's message account. What the transport does not charge stays there and pays
    for later messages. It does not go back to the account that exits.
13. **The route of a bridge is fixed.** A move to a new portal, or to a transport that
    names the spoke with another domain, needs a new bridge with a new id. The old
    bridge then winds down by its own means: while it is enabled, its tokens sell and
    its tUSD redeems through the old portal. Nothing moves what one bridge owes to
    another bridge. A route that is wrong when the bridge is added stays wrong: add the
    bridge again under another id, and never enable the first.
14. **Sandwiching.** An order settles at the hub's prices when it arrives, some blocks
    after the payer signed. The order's minimum bounds the loss. btcli defaults to 5%
    and the swap page to 1%. The pool's swap limits make a large push slow.
15. **Credits are final.** They cannot be sold, moved or refunded. They belong to one
    address at one service on one subnet. A subnet that is dissolved clears them.
16. **Credits can be fewer than the dollars paid.** They count the alpha at the lower of
    the slow price and the spot price, after two pool fees. The quote shows the number
    before the payer signs.
17. **The time-weighted price needs history.** Credits orders are refunded until the
    pool has 300 blocks of history, and whenever the oracle feed is older than 300
    blocks.
18. **The time-weighted price can be moved by a party that holds the pool's price for a
    long time.** The party pays the pool's fee and the arbitrage against it for the
    whole period. Only a lower price matters, and a lower price gives fewer credits, not
    more.
19. **An index hotkey earns on less than all of its stake if fewer than 4 validators
    qualify.** Each child gets at most 25%.
20. **The index rule can be gamed at its edges.** A validator earns a place among the 8
    by its dividend of the last epoch. A validator at the edge can change its behaviour
    around the refresh. The place moves stake weight, never the stake.
21. **A child keeps its childkey take** of what it earns on the index's stake. The rule
    skips children whose take is above the highest delegate take.
22. **A market is for ever.** A netuid has one market. After the subnet is dissolved the
    token only redeems TAO. If the netuid is registered again, the new subnet cannot
    have a token in version 1.
23. **Dissolution pays in TAO at the chain's terms.** Holders of the alpha token share
    what the vault received. They do not choose the time.
24. **Virtual shares keep a trace of the earnings.** `V / (shares + V)` of a vault's
    earnings stay in the vault without an owner. For a vault of 1,000 alpha that is one
    millionth.
25. **Dust.** The vault account keeps the existential deposit from its first stake. The
    stablecoin has 6 decimals and the hub 9: the part of a release below one millionth
    of a dollar stays in the vault. A sale of canonical TAO that would leave the reserve
    account between zero and the existential deposit is refunded.
26. **Gifts.** Anyone can send TAO to the hub account, the reserve account or a vault
    account, and can transfer stake to a vault. No order reads those balances, except
    two: the reserve check (a gift only helps) and the wind-down of a dissolved market
    (a gift goes to the holders). Stake that is given to a vault raises the rate for all
    holders and counts toward the market's cap, so a gift can make purchases fail until
    root raises the cap.
27. **A wrong address in the registry.** Root passes the token's address when it lists a
    market. The portal creates the token at its own CREATE2 address in any case and
    emits `RegistryMismatch` if the two differ. Root corrects the registry with
    `Rails.register_token`. Until then the registry names a wrong address.
28. **Token names are fixed at creation.** A subnet that changes its name keeps the old
    token name and symbol. Two subnets can have the same symbol: the registry and the
    netuid tell them apart.
29. **Unpause is slow by design.** Only the owner resumes a contract, through the
    48-hour timelock.
30. **The rig is not a security model.** It uses three bridge signers on one machine,
    a threshold of three, one relayer, a timelock of zero seconds and public
    development keys.
31. **The fee baselines of the runtime do not cover the new calls.** That is a release
    step that needs a human decision. `spec_version` is 499 in this change.
32. **MEV shield.** btcli sends `swap_pool` and `bridge_out` through the MEV shield by
    default. A payment from a spoke cannot be shielded: it is public on the spoke before
    it arrives.
33. **A deferred message arrives late.** Its payee waits until the hub pays more, the
    charge falls, or someone pays the difference. The payee can pay it: `Gateway.send`
    is open to all. The messages arrive in another order than the hub made them. The
    spoke is built for that (I37).
34. **Anyone can have an unpaid message deferred.** `Gateway.flush` defers the head of
    a queue if the transport's charge is above what the hub pays at that moment and the
    caller adds nothing. So a short rise of the charge can leave messages deferred. They
    lose their place in line and nothing else: a keeper sends each one as soon as the
    hub pays for it. A message that the hub pays for cannot be deferred through the
    gateway.
35. **A new gateway address strands the messages in flight.** A portal obeys only the
    gateway address that it knows (I21). A message that the old gateway handed to the
    transport, and that has not arrived when the portal's owner names a new gateway,
    is refused on arrival. The hub has already let it go. So upgrade the gateway in
    place. If a new address cannot be avoided: pause the hub, wait until the transport
    has delivered every message, and change the address on both sides after that.
36. **An order that the hub does not take waits at the transport.** That is the case
    while the hub is paused and while the order's bridge is disabled. The payer's
    funds stay locked on the spoke for that time. The hub does not refund such an
    order, because it does not know whether the portal is at fault. If a bridge is
    never enabled again, the owner of its portal has to return those funds by an
    upgrade. A lack of room is no longer a reason: an order that used a slot has its
    room. Only an order from a portal that used no slot can wait for room, and the
    portal in this repository sends none.
37. **A portal can run out of order slots.** Then a deposit or a sale reverts, and the
    payer keeps the funds. It happens when the hub's messages do not arrive, when the
    bridge's account is not paid into, and when many orders are on their way at once.
    A person can use up the slots with small orders. Each must be the least deposit
    of the chain or more and costs its payer gas on the spoke, and its answer brings
    a higher limit, so the portal is short only for as long as the person keeps
    sending. Root sets the number of slots.
38. **A slot holds TAO that does nothing else.** For each slot that is out, the
    bridge's account holds one reserve and the queue keeps one place. Set the number
    of slots to the orders that should be on their way at one time, not higher.
39. **The order limit travels with messages.** The portal learns its slots only from
    a message of the hub that arrives. No single message matters: the limit is a
    total, and every payment says it. But if no message with the limit arrives for
    long, the portal runs out of slots while the hub counts them as out. Then someone
    has to make one message arrive: pay for a deferred one, or have the hub send the
    limit alone (`Rails.grant_slots`) and pay the bridge's ceiling for it. A keeper
    does. A person can call `grant_slots` again and again. Each call pays the most
    that its message can cost, so the calls cost the bridge's account nothing. They
    can fill the free places of the queue until a keeper empties it (risk 11).
40. **Anyone defers a stale head.** If no keeper runs for 300 blocks, anyone can defer
    the message at the head of a queue, and then the next one after 300 more. A
    deferred message loses its place in line and nothing else: a keeper sends it when
    it runs again.
41. **A chain with a very long list of parents has no index hotkeys.** After the
    runtime upgrade the chain measures the longest list of parents (I46). If it has
    more than 256 entries, no index opens: `Rails.open_market` fails with
    `ParentKeysTooLong`, and that chain has no subnet tokens until a later runtime
    deals with the list. The same holds until the measurement is finished, and for a
    chain that carries older state and has not run the upgrade: nothing is measured
    there. The longest lists today: 61 entries on mainnet, 129 on testnet, 1 on
    devnet. The measurement reads every list once, in the idle time of blocks: 1,529
    lists on mainnet, 985 on testnet. A block with a second of idle time has room
    for thousands of lists.

42. **The protocol pays for every message.** A person can make the protocol spend gas
    with deposits that must be refunded: one that asks for more than the route gives,
    for example. Each such deposit costs its payer the gas of a transaction on the
    spoke and locks at least the least deposit until the refund arrives. It costs the
    protocol two deliveries and one call of the keeper. The order slots bound how
    many are on their way at one time. If this is used against the protocol, root
    raises the least deposit, or the guardian pauses.
43. **Base to Bittensor does not wait for Ethereum.** See trust assumption 9. A signer
    waits 10 blocks of Base, about 20 seconds. Ethereum finalizes after about 15
    minutes. A deeper reorganisation of Base has not happened, and the sequencer is
    one party. The limits of the chain are what bounds the loss. The buffer is the
    signers' setting (`reorgPeriod`): more than two thirds of the signers decide the
    shortest wait that still passes.
44. **The set of signers is fixed in the security module.** A validator node that
    leaves keeps its signer in the set until the owner names a new module: on the
    spoke that takes the 48 hours of the timelock. A node that joins has no signer in
    the set until then.
45. **The limits count in dollars at the hub's prices.** TAO counts at the higher of
    the pool's time-weighted price and the oracle's price. A wrong price moves what
    the windows admit. The oracle's accepted price rises about 2% an hour at most,
    and a higher price admits less, not more.
46. **The portal's copy of the limits can be behind.** Until a message of the limits
    arrives, the portal applies the older ones. Then the portal can take a deposit
    that the hub refunds, or refuse one that the hub would take. No funds are at
    risk: the hub's count decides.
47. **A window of the portal is used by deposits that the hub then refunds** until the
    refund arrives. A person can fill a subnet's or a basket's window on the portal
    for the time of a round trip with deposits that must be refunded. The hub's
    windows are not used by them. The portal counts deposits for credits under the
    chain's rate only: the hub counts them under the subnet's market, whose id the
    portal does not know, and refunds those that the market's window does not admit
    (`test_CreditsUseOnlyTheChainsRate`).
48. **A contract wallet is verified on its own chain.** A service that takes requests
    of a contract payer asks that chain whether the wallet accepts the signature
    (ERC-1271, and EIP-6492 before the wallet is deployed). The service trusts the
    RPC endpoint that it asks. A wallet can change its owners: the credit belongs to
    the address, and whoever controls the address spends it.
49. **A basket's yield is realized only by a harvest.** Nobody is paid to harvest, and
    a harvest costs the weight of a root claim. What is not harvested is not in the
    index: a holder who sells before a harvest leaves that part to the others. What a
    harvest adds counts over one basket period, so a holder who sells within that
    period leaves a part of it too. Who harvests chooses the block, and so the price
    at which the claim sells the subnet alpha. The claim is the chain's own
    (`claim_root_with_hotkey`), with the chain's own limits on that sale. The hub adds
    none. A harvest takes any validator, and its caller pays for the claim there. On a
    copy of mainnet's state of 2 December 2026, a harvest at each of the eight
    validators with the most stake on root declared 0.54 to 0.69 seconds of block
    time, and was charged 0.16 to 0.21 seconds: 0.04 to 0.05 TAO. It was charged that
    also when it brought nothing. The cost follows the validator's fund, which had
    about 130 subnet positions, not what the basket earned. So the operator's keeper
    harvests, and harvests a validator when the claim is worth its fee (section 11).
50. **The chain can hold root stake.** `RootStakeUnlockInterval` is zero on mainnet
    now. If governance sets it, the stake at a validator cannot leave for that many
    blocks after the last stake, unstake or claim there. A sale or a rebalance of a
    basket then fails, and a sale is refunded. Anyone could keep a basket inside the
    hold with small gifts of stake. A harvest at a validator that left the list fails
    too: its claim stakes there, and its unstake follows in the same step. A basket
    needs an exemption, or a queue of unstakes, before that value is set.
51. **A validator that swaps its hotkey stops its baskets.** See I63. The basket takes
    no order for at least the 48 hours of the weight delay, until root's list names
    the new hotkey in the place of the old one. The validators of a
    basket are few and root chooses them. A validator at which the basket has less
    than one part in 10,000 of its stake can swap without stopping the basket: the
    shares are then priced that much too low until root lists the new hotkey.
52. **The caps of a validator do not force stake out.** What the stake earns, and a
    gift of stake, can take a validator above its caps. A rebalance moves stake only
    toward the weights. A validator that is no longer registered on root keeps the
    basket's stake, which earns nothing there, until root gives it the weight zero
    and a rebalance moves the stake.
53. **Gifts to a basket.** Anyone can transfer stake on root to a basket's account at
    one of its validators, or send it TAO. Both raise what a share is worth at once:
    the giver pays, and the holders gain. A gift counts toward the basket's cap, so
    it can make purchases fail until root raises the cap. Stake that is given at a
    hotkey that the basket does not list is not counted.
54. **TAO can be idle in a basket's account.** An unstake that leaves less than the
    smallest nomination at a validator (0.02 TAO on mainnet) pays that rest out. It
    counts for the shares and pays the next sale, but it earns nothing until a
    rebalance stakes it. A basket's account keeps the existential deposit from its
    first stake.
55. **The weight of a basket's order does not cover every state of the staking
    pallet.** A stake on root first settles the validator's queued dividend credits.
    The chain's own stake calls do not weigh that work either: the staking pallet
    says so at `add_stake`. The benchmarks of the basket routes stake at eight
    validators that have nothing queued. `Rails.harvest_basket` declares the weight
    of the claim at that validator on top of its own. What the unstakes read of the
    vault's list of hotkeys is covered (I71).
56. **Lock-and-mint is reserved, not built.** The shape of the wrapped gamma token and
    its unlock are not decided. The reserved call, message kind and storage do
    nothing (I59).
57. **The list of the hotkeys of a vault can be longer than its validators.** Each
    hotkey in the list costs each unstake of the vault 14 reads (I71). Two things make
    a list longer than the hub's own stake needs.
    - A validator that left a basket can stay in the list. The staking pallet keeps a
      hotkey while a rest of a claim is owed there, and rounding leaves such a rest:
      a test on the real pallet found 2 fund shares after a claim and an unstake of
      everything. So the weight of a sale of a basket grows with each validator that
      the basket ever had: up to 16 times 14 reads each. The account of a basket
      stakes at 64 hotkeys at most (I70). A basket has 8 validators at most at a time,
      so its account has room for 56 that left. After that a list with a new validator
      does not come into force: the rebalance fails as a whole
      (`TooManyStakingHotkeys`), the basket goes on with the list that it has, and
      root opens a new basket. `SubtensorModule.StakingHotkeys` of the basket's
      account shows how many places are taken.
    - Someone can fill the lists of a future vault before the runtime protects the
      hub's accounts (I70): up to 128 hotkeys by transfers of stake, and up to 256,
      with their ownership, by a swap of a coldkey into the account. A basket does
      not open at such an account (I72). A subnet has one vault. With fewer than 256
      hotkeys its market opens, and each sale of its alpha token pays for the list:
      at 128 hotkeys about 1,800 reads. With 256 the vault cannot stake at its index
      hotkey, and every purchase is refunded. A hotkey that the account owns earns
      stake for it with no check. Only a migration clears such an account. So read
      `StakingHotkeys` and `OwnedHotkeys` of every future vault before the upgrade
      and before a market opens (design document, section 11).
58. **A claim can fail, and it pays nothing below the chain's threshold.** The claim
    is the chain's own. It fails while the chain holds back the validator's dividend
    credits (`BasketDepositPending`), or if the validator's fund is more than one
    claim may handle (`RootClaimTooHeavy`). The harvest then changes nothing, and
    anyone harvests again later. A claim of less than `RootClaimableThreshold`
    (0.0005 TAO by default) pays nothing, and that stays owed. At a validator that
    left a basket the stake is gone, so what is owed there does not grow: a rest
    below the threshold is never claimed. A harvest at a validator that is not in the
    list moves all that the basket has there to its account: also stake that someone
    gave the basket there.
59. **An upgrade must keep the storage of the portal and the gateway in place.** Both
    are behind a proxy, and their state has no reserved gaps: a new version adds its
    variables after the last one. The portal's storage changed while this work grew
    (the limits, the baskets). No version of it is deployed on a public chain, so
    nothing depends on an older order.
60. **The measured weights are those of commit `a2db0a7be`.** After that commit the
    staking pallet got the cap of I70. The reference machine then measured the hub and
    the pool again, for commit `af88d0ba7` (run 47098502032), and the workflow found
    no value to change. After that run a harvest got its least (I73). The hub's part
    of it is one comparison. The staking pallet's part is two reads of its record of
    the vault's claims, and the weight of the claim counts them
    (`claim_root_weight`), so they are not in the hub's measured value and need not
    be. No other call of the hub or of the pool changed. So the measured values stand
    for the code as it is. The next reference run confirms that, or corrects it.
61. **Every order costs the gateway the gas of the heaviest route.** `Rails.execute`
    declares the highest of its benchmarks for every order: 19 milliseconds, or
    478,000 gas, with the measured weights. That is the sale of a basket. A deposit
    for TAO alone measures 4 milliseconds. The protocol pays this gas (decision 46).
    A weight for each route would lower it. It would also need a proof, for each
    pair of what an order pays with and what it buys, of which benchmark covers it.
    That is not built.
62. **A claim leaves a part of what the basket earned with the validator's other
    stakers.** What root stake earns at a validator is a part of the validator's
    fund: subnet alpha in up to 256 positions. A claim sells the claimant's part of
    each position for TAO. It does not sell a part that is worth less than 0.0001 TAO
    (`BasketClaimSliceDustTao`), or a part of a position that is itself small
    (`BasketClaimRowDustBps`, `BasketClaimRowDustCapTao`), up to 0.01 TAO for one
    part (`BasketClaimForfeitCapTao`). The claim still uses up all that the claimant
    earned, so those parts stay in the fund. A staker chooses when to claim. Anyone
    can harvest a basket, so without a rule anyone could make a basket claim while
    most of its parts are that small. On a copy of mainnet's state of 2 December
    2026, at the nine validators with the most stake on root, a claim of 0.005 TAO
    would leave 8% to 55% of it in the fund, one of 0.02 TAO 6% to 22%, one of 0.1
    TAO 0.2% to 2.4%, and one of 1 TAO 0% to 1.6%. So a harvest brings at least
    `MinHarvest`, 0.1 TAO (I73). What remains:
    - A harvest that brings the least can still leave a few percent. The part that
      does not shrink with a larger claim is the small positions of the fund, which
      the staking pallet moves into the fund's TAO over time.
    - Root sets the staking pallet's floors (`sudo_set_basket_claim_dust`).
      `MinHarvest` is a constant of the runtime. If root raises a floor, the least
      must rise with a runtime upgrade. A test holds it to a thousand times the
      floor of one part, as the runtime ships it.
    - A small basket harvests rarely. A basket with 20 TAO at a validator that earns
      8% a year reaches the least there in about three weeks. Until then what it
      earned is not in the index (risk 49).
    - At a validator that left the list the rule does not hold, and a small rest can
      lose a part.
    - The hub trusts the staking pallet's word on whether a claim was carried out:
      the pallet's record of what the vault claimed at the validator moved, or it did
      not. A claim that the pallet does not carry out, because it is below the
      pallet's own least (risk 58), uses up nothing and passes. The pallet carries
      out a claim of any size while the validator's fund holds a position that no
      pool can buy, to write that position off. Such a claim can bring nothing, and
      the hub refuses it as it refuses a small one.
63. **A copy of the contracts under the canonical names.** A portal's label keeps an
    honest test apart from the canonical deployment (I74). It does not stop a
    dishonest copy: anyone can deploy these contracts with no label, and that
    portal's tokens then have the canonical names.
    - What makes a token canonical is its address: the address that the hub's
      registry lists for the bridge (`Rails.Tokens`), created by the portal that the
      hub knows (`Tusd.Bridges`). The swap page reads the tokens from the portal of
      its own configuration, and from no list.
    - The pilot (since removed with the old local rig) was an honest test of this kind on Base
      mainnet. Its transport is its own, its portal has the label `TEST unofficial`,
      its page says that it is a test, and its caps are 100 dollars: test keys hold
      every role, and root on its hub is a development key that everyone knows.

## 8. Tests

| What | Where | Run |
| --- | --- | --- |
| tUSD: 18 unit tests, benchmarks as tests | `pallets/tusd/src/tests.rs` | `cargo test -p pallet-tusd --all-features` |
| Pool: 34 unit tests, benchmarks as tests | `pallets/canonical-pool/src/tests.rs` | `cargo test -p pallet-canonical-pool --all-features` |
| Hub: 71 unit tests of orders, queues and vaults, 25 of the limits and of credits in one step, 32 of the baskets, and 36 benchmarks as tests | `pallets/rails/src/{tests,tests_limits,tests_baskets,benchmarking}.rs` | `cargo test -p pallet-rails --all-features` |
| Index hotkey: 29 tests on the real pallet, 6 tests of the measurement of the lists of parents, and 2 benchmarks of its idle step as tests | `pallets/subtensor/src/tests/index_hotkey.rs`, `pallets/subtensor/src/migrations/migrate_measure_longest_parent_keys.rs`, `pallets/subtensor/src/benchmarks/benchmarks.rs` | `cargo test -p pallet-subtensor --all-features -- index_hotkey longest_parent refresh_index index_refresh_scan` |
| Credits for a bridged payer, and the two events of a spend: 9 tests | `pallets/subtensor/src/tests/gamma_credits.rs` | `cargo test -p pallet-subtensor --all-features gamma_credits` |
| Staking for the hub, with a real dissolution, staking, unstaking and claiming on root, and the protection of the hub's accounts: 20 tests | `pallets/subtensor/src/tests/rails_staking.rs` | `cargo test -p pallet-subtensor --all-features rails_staking` |
| The production runtime through the precompile: 12 tests. A deposit becomes credit in one dispatch, each refund path, a basket with eight validators within the gas limit, the staking pallet's protection of the hub's accounts, the heaviest calls of a basket within the limits of a block, the least harvest against the staking pallet's floor, and every route of the hub's benchmarks on the fixtures that they use | `runtime/tests/rails.rs` | `cargo test -p node-subtensor-runtime --all-features --test rails` |
| Precompile and wire format, with golden vectors | `precompiles/src/{rails,rails_wire}.rs` | `cargo test -p subtensor-precompiles --all-features rails` |
| Contracts: 171 tests. Unit, fuzz (512 runs) and 10 invariants (64 runs of 128 calls). They include the limits under the ceiling, a contract wallet that deposits, sells and is refunded, and the basket token | `contracts/evm/test` | `just rails-contracts` |
| Requests of a payer on another chain (`btauth/1-evm`): 30 tests, with ERC-1271 and EIP-6492 against a simulated chain | `sdk/python/tests/unit/test_http_auth_evm.py` | `uv run --no-sync pytest tests/unit/test_http_auth_evm.py` in `sdk/python` |

The unit tests of the hub call `try_state` of the three pallets after each operation.

The benchmarks as tests run on the pallets' mock runtimes. The reference weights come
from the production runtime, so the benchmarks must run there too. They do: build the
node with `--features runtime-benchmarks`, then run `node-subtensor benchmark pallet
--genesis-builder=runtime --genesis-builder-preset=benchmark --pallet=pallet_rails
--extrinsic='*'`, and the same for `pallet_tusd`, `pallet_canonical_pool`, and
`pallet_subtensor` with `refresh_index` and `index_refresh_scan`.
`scripts/benchmark_action.sh` does this for every pallet on the reference machine.

The reference machine measured the hub and the pool (risk 1). The workflow's patch for
their two weight files is in the repository as the run made it: `weight-compare`
compared each value with its measurement, and `scripts/benchmark_action.py` replaced
the values that the comparison named. Every test of the workspace passes with them,
and so do the fee baselines, unchanged. No number that another machine measured is in
the repository.

The hub was also rehearsed on a copy of mainnet's state (with a script that is no
longer in the repository: it drove the gateway that the bridge validators replaced): a fork of a test chain that has Finney's state
of 2 December 2026, with this branch's runtime. The fork reads the chain and writes
nothing to it. The script does root's steps of a launch. Then it sends orders for TAO,
for the alpha of subnets 64 and 51, for credits at a service and for a basket of the
eight validators with the most stake on root. It sends orders that the hub must
refund, harvests at each validator, and changes the basket's list twice, each time
after the 48 hours of the weight delay. A development account stands in for the
gateway, so the transport and the EVM take no part: the rig tests those. The numbers
of risks 49 and 62 are from that run.

The pilot's commands (since removed) were rehearsed on one machine, in the
order of its runbook: a fork of Base mainnet as Base, with Circle's USDC and Safe's
contracts as they are there, and a local chain of this runtime as the hub. The run
deployed a transport on both, started the four signers, the relayer and the keeper
from the pilot's compose file, sent root's calls, and moved one to three dollars down
every path, from a script and from the page in a browser. Root's calls and orders of
one and two dollars were also run on the fork of the copy of mainnet's state.

## 9. Static analysis of the contracts

`forge lint` passes with four lints excluded in `contracts/evm/foundry.toml`. Each was
reviewed:

- `reentrancy-events`: the external calls go to the transport's Mailbox, to the hub's
  precompile, or to this system's own vault and tokens. State is written before the
  calls, and answers are marked as carried out first.
- `calls-loop`: `Gateway.flush` takes a bounded number of messages.
- `arbitrary-send-eth`: the transport's fee goes to the Mailbox and the change goes
  back to the payer.
- `missing-zero-check`: zero has a meaning for a guardian (none) and for a security
  module (the transport's default).

## 10. Questions that deserve the auditor's time

1. Can any sequence of orders, refunds and reordered answers make a spoke's tokens or
   a vault's releases differ from the hub's counts (I5, I25)?
2. Is every failure after `NextOrder` moves either a full rollback with a refund, or a
   revert of the whole call (I12)? Look at `settle`, `enqueue` and a full outbox.
3. Does any exemption of the index hotkey reach an ordinary hotkey (I16, I17)?
4. Is the share arithmetic safe at the extremes: an empty vault, a vault that lost
   alpha, a gift of stake, the first buyer (I14)?
5. Is the strict decoder in `rails_wire.rs` complete, and do the two sides agree on
   every byte (I26)?
6. What can an upgrade of the gateway or the portal do that sections 4 and 5 do not
   list?
7. Can a message of one bridge be paid for with the TAO of another, can TAO leave the
   message account of a bridge in any way other than `ack_outbound`, or can a queued
   message be left without its reserve (I29, I30)?
8. Can what the portal owes differ from what the hub ordered less what the vault
   released (I31)? Look at `Portal._pay`.
9. Can a portal hold an order slot that the hub does not count, or send an order that
   is not below the hub's order limit (I39, I40, I42)? Look at `raise_order_limit`,
   `take_order` and `Portal._raiseOrderLimit`, with messages that arrive late, twice,
   out of order or not at all.
10. Can any write make a list of parents longer than 100 entries and longer than it
    was before that write (I46)? The weight of an index hotkey's refresh rests on the
    answer "no". That code is not new in this change. Look at
    `persist_child_parent_relations` and `parent_child_swap_hotkey`.
11. Can a message change state without being counted against the limits of its chain,
    or be counted and then refunded with its count kept (I48)? Look at `carried`,
    `count` and the storage layer in `settle`.
12. Do the hub's windows and the portal's agree on every input (I49)? Look at
    `RateWindow::under_new_terms` and `RateLimit.consumeUnder`, and at the shared
    vectors.
13. Can any message of the hub, real or forged, open the portal wider than its
    ceiling (I53)? Look at `Portal.limits`, `_setLimits` and `setCeiling`.
14. Can a credit be written for a payer without its chain, or for another chain than
    the one that the deposit came from (I56)? Look at `buy_credits`.
15. Is the share arithmetic of a basket safe at the extremes: an empty basket, a gift
    of stake or of TAO, an unstake that frees more than was asked, a harvest inside a
    purchase's block, a list that changes (I61, I62, I64)? Look at `basket_holdings`,
    `mint_basket`, `redeem_basket` and `do_harvest_basket`.
16. Is there a way for stake of a basket to leave the validators of its list other
    than a validator's hotkey swap, and does `sound_holdings` catch each (I63)?
17. Can an account other than the hub's make the list of the hotkeys of a vault
    longer (I70)? The weights count the list as it is (I71), so a longer list is paid
    for, but it makes every sale dearer for the protocol. Look at the callers of
    `account_rejects_staking_hotkey_growth` and of `ensure_staking_hotkeys_can_grow`
    in the staking pallet, and at every write of `Owner` and `SubnetOwner`: what a
    hotkey or a subnet earns is staked for its owner with no check.
18. Does any route of `Rails.execute` do more than the heaviest benchmark and the
    reads of I71 (I69)? Look at `route_order` and at the weight of `execute`.

## 11. Operations: what to watch, and who acts

Each line is a state of one bridge, how it shows, and what ends it. `btcli bridge list`
shows the queue, the deferred messages, the order slots, the reserve, the ceiling and
what the account can pay. No line needs root.

| State | How it shows | Who ends it, and how |
| --- | --- | --- |
| Messages wait in the queue | `btcli bridge list`: waiting is above zero and does not fall | Anyone: `Gateway.flush(bridge, limit)`, or `btcli bridge flush`. A keeper does this all the time |
| Messages are deferred | Events `Rails.MessageDeferred` and `Gateway.MessageDeferred`. `btcli bridge list` gives their numbers. The keeper reports each one | Anyone: pay the difference for one message, `Gateway.send(bridge, nonce)` with value, or `btcli bridge flush --message`. Anyone: pay into the account, `Rails.fund_messages`. Root: raise the ceiling, `Rails.set_message_reserve`. Then a keeper sends the messages |
| The portal is short of order slots | `Portal.orderSlots` is low or zero: deposits and sales revert with `NoOrderSlot`. `btcli bridge list`: few slots are out, or the slots are out and messages wait | If messages wait: as in the two lines above, the order limit arrives with any one of them. If the account is short: anyone pays in. Then anyone: `Rails.grant_slots(bridge)`, for the bridge's ceiling. A keeper does this |
| The hub's order limit does not reach the portal | `Portal.orderLimit` stays below `Rails.OrderLimit`, and no waiting message carries the hub's limit (`btcli bridge list --json`: `order_limit_waiting`). The messages that carried it are lost, or the portal cannot carry them out | Anyone: `Rails.grant_slots(bridge)`, for the bridge's ceiling. The hub sends the limit again, and the portal has every slot. A keeper does this when the portal is short of slots |
| The gateway cannot hand over the head of a queue | A call of `Gateway.flush` fails, also in simulation, and the head stays the same. The keeper raises an alert with the message's number and the reason | The owner of the transport repairs it. After 300 blocks anyone defers the message, `Rails.defer_outbound(bridge, nonce)`: a keeper does. Root can do it at once. The message stays in the hub, and anyone sends it later with `Gateway.send` |
| The queue has no place left | Exits and `Rails.grant_slots` fail with `OutboxFull`, and the hub gives no new slot | Anyone: `Gateway.flush` |
| The hub or the gateway is paused, or a bridge is disabled | Orders wait at the transport. `nextOutbound` gives nothing | Root resumes the hub and enables the bridge. The owner resumes the gateway through the timelock |
| A relayer's account is low on one chain | The relayer's metric `hyperlane_wallet_balance`. Messages wait longer | The operator sends ETH on the spoke or TAO on Bittensor's EVM. See [operate the bridge](docs/guides/bridge-operations.mdx) |
| The portal has no coin for the transport's charge | Deposits and sales revert with `TransportNotFunded`. `Portal.transportFee()` is above the portal's balance | Anyone sends the portal coin |
| A window of a chain is used up | Orders are refunded with `RateLimited`, and the portal refuses deposits. `btcli bridge limits` shows what each window admits now | It refills over one hour. Root raises the rate (`Rails.set_bridge_limits`), and the timelock raises the portal's ceiling first if the rate is above it |
| A basket takes no order | Orders are refunded with `BasketImpaired`. `RailsApi.basket_stakes` shows a validator that holds nothing | Within a few blocks the walk of the baskets finds the new hotkey at the validator's uid and the basket follows it (`BasketFollowedHotkey`). A basket of several validators stays impaired: root can only leave it to sales |
| A new list of a basket does not come into force | `Rails.rebalance_basket` fails with `TooManyStakingHotkeys`. `SubtensorModule.StakingHotkeys` of the basket's account has 64 hotkeys | Cannot happen to a basket of the hub: it stakes at one validator |
| A basket's stake has earned and nobody claimed | `RailsApi.basket_rate` does not rise | The keeper: `Rails.harvest_basket(basket, validator)`, for each validator, and once for a validator that left the list. It asks first what a claim would bring (`BetaBasketRuntimeApi.get_basket_claim_preview` with the basket's account), and harvests when that is `MinHarvest` or more and worth the fee. A harvest that would bring less fails with `HarvestTooSmall`. See [operate the bridge](docs/guides/bridge-operations.mdx) |
