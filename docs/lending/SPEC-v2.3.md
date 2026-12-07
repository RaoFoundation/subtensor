---
title: "Synthetic-mint shorts: spec v2.3"
description: "Normative specification of the shorts-only lending pallet: prices, cover, interest, default and deregistration settlement."
---

# Synthetic-mint shorts: spec v2.3

Status: design decided by Jacob on 2026-12-01, with the updates of 2026-12-02 to 2026-12-04 UTC (section 17) applied in the text. This spec stands alone. It replaces every earlier lending spec (v2.0 to v2.2) for the rewrite from `main`. It covers shorts only. Longs were removed from this spec on 2026-12-01; they are specified in `SPEC-longs.md` (2026-12-02 UTC) and ship in the same runtime upgrade behind their own sudo switch.

All times are in blocks (12 s each, 7,200 a day). All amounts are in rao (1 TAO = 10^9 rao). "Sudo" means a root-origin call.

## 1. What a short is

A short lets an account bet that a subnet's alpha price will fall.

* At open the chain **mints** `q` new alpha and **sells it into the subnet's pool** with the normal swap (fees included). The sale's TAO, the proceeds `P`, is locked in a custody account for the position.
* The holder also locks collateral `C`, in TAO, in the same custody account.
* The short owes `q` alpha. It pays interest on the value of that debt. The interest is taken from `C` and burned as TAO (update 38). It does not lower `q`.
* Everything a short pays after its open comes out of its custody account: `P` and `C`. The chain never takes TAO from the holder's free balance.
* The short ends in one of three ways, and each one retires the debt:
  * **close**: the holder buys `q` back;
  * **default**: the collateral is gone;
  * **deregistration**: the subnet is dissolved.
* **A short never ends by time** (update 36). There is no maximum duration and no expiry. A short that keeps paying its interest stays open until its holder closes it.

A short that pushes a subnet down until it is deregistered, then settles at the deregistration price and keeps the difference, is working as designed. That is a feature, not a bug.

Notation:

| Symbol | Meaning |
|---|---|
| `q` | alpha the short minted and owes |
| `P` | TAO proceeds of the mint's sale, locked |
| `C` | collateral TAO, locked |
| `spot` | the spot price of the subnet's pool, in TAO per alpha (section 2) |
| `T` | live pool TAO of the subnet (`SubnetTAO`) |
| `M` | cover multiple, `cover_bps / 10,000` |

## 2. Prices: no new average; spot inside lending, SubnetMovingPrice for dereg settlement

Lending adds no price average. It adds no price storage to pallet-subtensor.

* **Spot** is the price of the subnet's pool, as the swap reports it. Inside lending, spot is the price for:
  * the minimum size (section 3), read at the start of the block of the open;
  * the cover (section 4), read at the start of the block of the open;
  * the utilisation `u` and the debt value that interest is charged on (section 7), read once per block.
* **The start of a block** (update 31). The checks of an open read the spot price and the pool TAO as they were at the start of the block: after the chain's own block step, before any extrinsic of the block and before lending's own trades of the block. A buy or a sale earlier in the same block does not move them. The chain records them once per block for every live subnet, while any switch of the pallet is on.
* **`SubnetMovingPrice`** is the price for the deregistration settlement (section 10). It is the price that `get_network_to_prune` ranks on. Lending reads it and never writes it.
* **The deregistration ranking and the emission code do not change.** `get_network_to_prune` and the emission code stay exactly as on mainnet `main`. The diff to them must be zero.
* **A short can change the emission of its subnet, through the alpha supply** (update 33). The emission code reads the subnet's total alpha supply. Alpha minted by an open short counts toward that supply (section 11). So an open short can move the subnet across a halving line, and the subnet's alpha emission is then halved while the short is open.

## 3. Who can open, and how much

`open_short(netuid, q, collateral, min_tao_out)` checks, in this order:

1. `IsShortingEnabled` is true, and the chain recorded the subnet's pool at the start of this block (section 2). Otherwise `ShortingDisabled`. The chain keeps the record only while a switch of the pallet is on, so no short opens in the block in which the first switch is turned on (`SPEC-longs.md`, FILL-IN 10).
2. The subnet is not being dissolved. Otherwise `DissolutionInProgress`.
3. The subnet is in the emission set, meaning the coinbase emits to it now (`get_subnets_to_emit_to`). Otherwise `SubnetNotInEmission`.
4. The caller has no open short on this subnet. One short per coldkey per subnet; otherwise `PositionExists`. The caller is also within the per-holder position limit: 32 positions, shorts and longs together; otherwise `TooManyPositions`. A long on the same subnet does not block a short: one coldkey may hold one of each.
5. `q > 0` and the mint keeps alpha issuance within the 21M cap. Otherwise `InvalidAmount` / `AlphaSupplyCap`.
6. The simulated sale pays at least `min_tao_out`. Otherwise `SlippageExceeded`.
7. **Minimum size:** `q × spot ≥ min_notional`, default **10 TAO**, with spot read at the start of the block. Otherwise `BelowMinNotional`.
8. **Cover** (section 4). Otherwise `CoverageNotMet`.
9. The caller can pay `C`. Otherwise `InsufficientBalance`.

There is no open-interest cap (section 5; update 37). No check reads the other shorts of the subnet.

Then the chain mints `q`, sells it, locks `P` and `C` in custody, records the position and schedules its first interest charge (section 7). Event: `PositionOpened { who, netuid, q, proceeds, collateral }`.

There is no minimum pool size, no per-block mint limit, no deposit, no increase and no age gate. When shorting is switched off, only new opens stop. Close, interest, default and deregistration settlement all keep working.

## 4. Cover

Each position must satisfy, at open:

`C + P ≥ M × max(P, q × spot)` with `M = 4` (`cover_bps = 40,000`).

* Spot is read at **the start of the block** (section 2; update 31). The short's own sale lowers the price, and a trade earlier in the same block moves it. The short is held to the price the block began with, not to a price that it or anyone made inside the block.
* The right side is rounded up, and `q × spot` is rounded down before the max.
* The check uses the position's own numbers only. There is no whole-book rule.
* On a pool, the sale pays less than `q × spot` (slippage and the fee), so `q × spot` is the larger term. `P` stays in the rule: the cover is never below `M × P`, so the proceeds of a sale can never be the whole cover of the short.
* Cover is checked only at open. `C` is fixed at open: there is no top-up. Interest charges reduce `C`, and a short whose `C` runs out defaults (section 8).

## 5. No size cap beyond the cover

There is no open-interest cap (update 37). Nothing bounds the size of a short, or the shorts of a subnet together, beyond each short's own cover (section 4) and the 21M alpha supply cap (section 3, check 5). There is no `max_short_share_bps` and no `ShortInterestCapExceeded`.

Each subnet still keeps the running sum `ShortProceedsTotal[netuid]`, equal to Σ `P` over all its open shorts (invariant 2). It is a book, not a limit. It uses stored proceeds, not current value, so it does not creep as the price moves. It changes by exactly the change in a position's stored `P`:

* `+P` on open;
* `−P` on close, default and deregistration settlement.

The entry is removed when the subnet's lending record is dropped.

**What this allows.** Selling minted alpha into the pool takes `P` out of it. On a 50/50 constant-product pool, ignoring fees, shorts with proceeds `ΣP` leave `T0 − ΣP` in the pool and its spot at `((T0 − ΣP) / T0)²` of the start. The cover asks every short for `C ≥ M × q × spot − P`, more than `(M − 1) × q × spot` since `P < q × spot`: at `M = 4` a short of any size locks at least three times its debt value as collateral. A large short moves the price, and its holder pays interest on `q × spot` at the rate rule of section 7.

## 6. No top-up, and close

* **There is no top-up** (update 7 of section 17). Collateral is fixed at open. A position is opened, and then it is closed in full, defaults or is settled at deregistration. There is no withdrawal of `C` or `P`, ever. `C` only falls, by the interest charged from it.
* **A close is paid from custody only** (update 14): the proceeds `P` and the collateral `C`. The chain never takes TAO from the holder's free balance for a close.
* **Close** `close_short(netuid, max_tao_in)` closes the **whole** position. There is no partial close. Steps:
  1. Settle accrued interest from `C` (section 7). Interest that `C` cannot pay is **forgiven** at a close (update 15).
  2. Buy exactly `q` alpha back from the pool with the normal swap (fees included), paying from `P` first and then `C`. Refuse with `SlippageExceeded` if the cost is above `max_tao_in`, and with `CloseInsolvent` if `P + C` cannot pay it.
  3. **Burn** the `q` bought. Alpha issuance and `SyntheticOutstanding` fall by `q`.
  4. Refund what is left of `P + C` to the holder. Remove the position and its interest schedule, and lower `ShortProceedsTotal` by `P`.
  Event: `PositionClosed { who, netuid, alpha, cost, refund }`.
* **The close is all or nothing.** A refused close changes nothing: no interest is taken and nothing is bought. The short stays open until the price falls far enough for `P + C` to pay for all of `q`, or until `C` runs out (section 8).
* **There is no price-triggered default.** A price above what `P + C` can pay does not end a short. Only a scheduled charge that leaves `C = 0` with interest still due does (section 8).
* A close is refused with `DissolutionInProgress` while the subnet is being dissolved (section 10).

## 7. Interest

**Base rate.**

`base = min(max(apr, y + m), cap)`

with `apr` = **20%**, `m` = `yield_margin_bps` = **5 percentage points**, `cap` = **200%**.

`y` is a simple approximation of the subnet's staker yield, chosen on 2026-12-03 (update 26):

`y = 2 × r`, in bps: `y_bps = 2 × r × 10,000`

* `r` is the subnet's root proportion, the chain's own `root_proportion(netuid)`: `w × T_root / (w × T_root + alpha issuance of the subnet)`, with `w` the TAO weight and `T_root` the TAO on the root subnet. It is a fraction from 0 to 1.
* `y` reads nothing else: no emission, no emission-set check, no `SubnetAlphaOut` and no validator share.
* `y_bps` is rounded to the nearest bps. It is at most 20,000.
* Examples: `r = 12.83%` gives `y = 25.66%` and `base = 30.66%`. `r = 96%` gives `y = 192%` and `base = 197%`.
* The code reads `y` through one function (`lending_staker_yield_bps` of pallet-subtensor), so the rule can be replaced in one place.

Why: borrowing alpha must always cost more than holding it earns.

**Rate.** With utilisation `u = q × spot / (C + P)`:

`rate = min(cap, base × max(1, u))`

The rate is linear above `u = 1` and has no exponent parameter. The rate rule is final and has no other terms.

**Accrual and charge.**

* Interest accrues per block on the debt value `q × spot`, at the rate read from that block's spot, `C`, `P` and `y`. The spot of a block is the pool price at the start of the block, after the chain's own block step.
* A move of the price counts for the blocks that it lasts. A pump of one block changes the interest of a charge by one block's part of what the same pump would add over all the blocks of the charge.
* It is **charged** from `C` once in every window of `charge_interval_blocks`, default **1,800 (4 times a day)**, at a random block of the window (update 34).
* **The windows.** The chain's blocks are cut into windows of `charge_interval_blocks`, the same for every position: window `n` is the blocks `n × interval` to `(n + 1) × interval − 1`. A short is charged once in each window after the one it was opened in. After a charge, its next charge is in the next window. There is no grid of each position any more.
* **The block of a charge is random and is decided at that block.** At each block of the window, a short that has not been charged in the window is charged with probability one over the blocks the window has left, this block included. So it is charged exactly once in the window, every block of the window is equally likely, and it has been charged by the last block. The coin of a block reads the hash of the parent block, mixed with the id of the position and the window. Nothing about the block is stored, and nothing on chain can compute it before that block. Section "The schedule" below has the rule in full.
* **The amount is everything owed since the charge before**, whatever the number of blocks between the two. Two charges of a short are between 1 and `2 × interval − 1` blocks apart, and `interval` blocks apart on average.
* The charges of a block run in `on_initialize`. There is no per-block budget (update 35): every short the draw picks in a block is charged in that block, however many others are picked with it.
* A charge that runs after the window it was due in (the hook did not run, or the interval changed) is one charge, for all the blocks since the charge before. The next one is in the window after the block it ran in.
* A close also settles accrued interest. A deregistration settlement charges no interest (section 10).

**What a check-up does** (updates 20 and 34). A charge is the check-up of a position. It runs once in every charge window, at a random block:

* a short pays its normal interest;
* a short that the charge leaves with `C = 0` and interest still due defaults (section 8).

**The schedule** (update 34, decided by Jacob on 2026-12-05). One rule decides when the chain charges a position: **once in a window, at a random block, decided at that block.** The chain schedules nothing else: a position never ends by time (update 36).

* **Why.** A block that everyone knows ahead of time can be traded against. With a known charge block, a default can be timed. Now no one knows the block.
* **The coin.** Think of a circle of 2^64 places. A position stands on one place for one window: its *ticket*, a hash of the window and of the position's id (its side, its subnet and its holder). A block points at one place: its *draw*, the first eight bytes of the hash of its parent block. The position fires at the block if its ticket is on the arc that starts at the draw and covers one part in `blocks left` of the circle. At the last block of the window the arc is the whole circle.
* **Why tickets** (FILL-IN 26). A coin for every open position in every block is one storage read per position per block. The chain keeps the positions of a window in the order of their tickets. The positions that fire at a block are those on one arc, so the hook reads them with one walk and reads no position that does not fire. The work of a block does not grow with the number of open positions.
* **What Jacob accepted with this rule.**
  * The author of the previous block sees its hash first and could grind it. That is not an issue.
  * A holder cannot know the exact block of a charge.
  * Random firing can put several charges in one block. It evens out statistically and is better overall.
* **What the rule does not hide** (FILL-IN 30, update 35). A window that has ended with positions left in it is taken whole in the next block, the oldest window first: the block of those positions can be computed. That happens only when the hook did not run. Since update 35 it no longer happens because a block was full: there is no per-block budget, so no position is pushed past its window by others.

**How accrual is computed.** No short is visited per block.

* Each subnet with open shorts has a **debt index** (`DebtIndexes[netuid]`): three running sums. Every block, `on_initialize` reads the subnet's spot and its base rate once, and adds one term to each sum:
  * `base × spot`;
  * `base × spot²`;
  * `cap × spot`.
* A position stores the three sums of its last accrual. At a charge or a close, `Δ` is the growth of a sum since then, and the interest for those blocks is:

  `q × min(Δ(cap × spot), max(Δ(base × spot), q / (C + P) × Δ(base × spot²))) / (10,000 × 2,628,000)`

* `C` and `P` do not change between two accruals. The three terms are the three branches of the rate rule, summed over the blocks: the base rate, `base × u`, and the cap.
* The result is the exact per-block sum when the position is in one branch for every block between two accruals. The usual case is `u ≤ 1` in every block: the rate is the base rate, and the interest is the base rate on the debt value of each block.
* When the blocks between two accruals are in different branches, the debt value and the base rate of each block still count in full. The `max(1, u)` step and the cap are then applied to the blocks as a whole, not block by block. The result is never below the base-rate interest and never above the cap interest of those blocks.
* The work per block is one step per subnet with open shorts. It does not grow with the number of positions. A charge or a close costs the same after one block as after a thousand.
* A subnet gets its index with its first short and loses it with its last. A short accrues from the block after its open to the block in which it ends.

**Interest is burned as TAO from the deposit** (update 38).

* The interest is taken from `C` only, never from `P`: an accrual charges `min(owed, C)`. Interest `C` cannot pay stays due until a scheduled charge defaults the short (section 8), and is forgiven at a close (section 6).
* The TAO taken is **burned**: it leaves the custody account and TAO total issuance. No pool and no account is credited.
* The charge makes **no trade**. The pool's TAO and alpha, its price and alpha issuance do not move. A charge cannot fail for want of a pool that trades.
* `q` is **not** reduced. The short still owes all of `q`, and `SyntheticOutstanding` does not change.
* The rate rule is unchanged: the flat base rate with its floor `apr`, the utilisation step and the cap.

Event: `InterestCharged { who, netuid, tao, rate_bps }`. `tao` is the interest that left `C` and was burned. `rate_bps` is the rate of the short at the block of the charge. The event has no `alpha_burned` field.

**Parameter changes apply at once** (update 25). Every sudo change of a parameter applies in the block of the call, also a change that raises a rate. There is no delay, no pending change and nothing to cancel. A new `apr_bps`, `yield_margin_bps` or `rate_cap_bps` counts from the next block's step of the debt index. Changes in `y` or `u` are not parameter changes and apply from the next block.

## 8. Default

A short defaults only at a scheduled charge that leaves `C = 0` with interest still due. A move of the price alone never defaults a short. Then:

1. `P` buys alpha back from the pool, up to `q`, and the bought alpha is **burned**. The buy is a trade of the chain: it pays no swap fee (update 19).
   * Alpha issuance and `SyntheticOutstanding` fall by the alpha bought, `b`.
   * If `P` can buy all of `q`, the chain buys exactly `q`. **The leftover TAO goes into the subnet's pool** (it is credited to `SubnetTAO`), with no alpha out. It is not refunded to the holder (update 28).
   * If `P` cannot buy all of `q`, it buys as much as it can, in one buy. TAO that this buy did not spend also goes into the pool.
   * **If the buy fails, all of `P` is sent into the subnet's pool** (`SubnetTAO`) in the same block, with no alpha out. Nothing is bought (update 17).
   * **A default refunds nothing to the holder**, in every case. All of what custody holds ends in the pool: spent on the buy-back or put in with no alpha out.
2. The remainder `q − b` moves from `SyntheticOutstanding` to `ResidualAlpha`. It stays counted in issuance and is never burned.
3. The unpaid interest is forgiven.
4. The position and its schedule are removed, and `ShortProceedsTotal` falls by `P`.

This rule is for the default only. A close by the holder (section 6) still refunds what is left of `P + C` to the holder. A holder whose short is in profit should close it before its collateral runs out.

Event: `ShortDefaulted { who, netuid, alpha_bought, tao_spent, tao_to_pool, residual_alpha }`. `tao_to_pool` is the TAO that went into the pool with no alpha out. Defaults and these trades can be front-run. That is accepted: MEV shield covers it and defaults are rare.

## 9. No maximum duration

A short never ends by time (update 36). There is no maximum duration, no end window, no expiry and no close by the chain.

* A short ends only when its holder closes it (section 6), when a scheduled charge leaves `C = 0` with interest still due (section 8), or at the deregistration settlement of its subnet (section 10).
* The chain's only scheduled work on a short is its interest charge, once in every charge window (section 7, "The schedule").
* A short that keeps paying its interest stays open for as long as its holder wants. A holder that wants out closes with its own price limit (`close_short` with `max_tao_in`).
* There is no `max_short_duration_blocks`, no overdue state, no retry of a close by the chain, and no `ShortExpired` or `ShortOverdue` event.

## 10. Deregistration settlement

When a subnet is dissolved, every open position on it is settled **in pages, one page a block** (update 39 of section 17). No cap on the positions of a subnet is needed: a subnet with more positions takes more blocks. Every position settles at what was frozen when the settlement started, so the number of pages and the order of the positions change nothing that a holder or the pot gets. The settlement settles every short and every long (`SPEC-longs.md` section 10) and, after its last page, drops the subnet's lending records.

The settlement walks no staker and pays no staker. **What the positions owe goes into the subnet's pot** (`SubnetTAO`). The cleanup's own staker walk is mainnet's and is not changed, except that it waits for the settlement: it pays no staker while a page is still to run. It then pays the pot as it does today.

The cleanup starts the settlement once, when it has counted the subnet's alpha and before it pays any of the pot (`on_dissolve`). The start freezes `S_dereg` and the counted alpha in `DissolveProgress[netuid]`. A subnet with no position is done at the start. Then, at the start of its staker walk, the cleanup runs one page a block (`settle_dissolution_page`) while the settlement is pending (`dissolution_pending`), and only when the block has room for the most a page can weigh (`dissolution_page_weight`).

A page does at most `MaxDissolveSettlementsPerBlock` steps (a runtime constant; 64 in the runtime, a FILL-IN). A step settles one short, sums the claim of one long, or pays one long. The stages run in order, and a page that ends one stage goes on with the next within its steps:

1. **Shorts.** Each page settles the first shorts left, as below. A settled short is removed, so no short is settled twice. What a page's shorts paid goes into `SubnetTAO` with that page.
2. **The split.** When no short is left, the split the longs settle on is frozen: the pot with every short's payment in it, the lifted TAO of the longs, and the counted alpha plus the collateral of the longs (`SPEC-longs.md` section 10).
3. **Claims.** Each page sums what the next longs are owed, walking the walk-away longs and then the buying longs from a cursor (the last holder summed). Nothing moves. A coldkey swap in this stage moves a long to a new key and so to a new place in the walk; the swap corrects the sum so that each long is counted exactly once.
4. **Payments.** When every claim is summed, what the pot can pay is fixed, and with it the one factor every payment is scaled by when the pot cannot pay every holder. Each page pays and removes the first longs left. A paid long is removed, so no long is paid twice. The payments of all pages together never pass what the pot can pay. `SubnetTAO` is lowered by what each page paid.
5. **The end.** The last page drops the subnet's lending records and its progress entry, and the cleanup's staker walk starts in the next block.

From the dissolution flag until the last page, no position of the subnet opens or closes (`DissolutionInProgress`) and its scheduled charges do not run (FILL-IN, awaiting Jacob: confirm that these stay refused until the last page).

For the shorts:

* `S_dereg` is the subnet's `SubnetMovingPrice`, the price that `get_network_to_prune` ranks on. It is read **once**, when the settlement starts, and every short of the subnet is settled at it, on whatever page. It is not the spot price.
* Each short owes `q × S_dereg`.
  * `min(q × S_dereg, custody)` is paid onto the subnet account and into the pot.
  * The rest of custody (`C + P`, minus what was paid) goes to the holder.
* There is no floor and no burned excess.
* The short's `q` leaves `SyntheticOutstanding` and `ShortProceedsTotal` falls by `P`.
* **The settlement charges no interest** (update 22; FILL-IN, awaiting Jacob: confirm). The interest that accrued since a short's last charge is simply not paid. From the dissolution flag to the last page of the settlement, the scheduled charges of the subnet do not run, and `close_short` is refused with `DissolutionInProgress`.
* **Settlement is infallible.** Every transfer uses balance operations that cannot fail: saturating math, existence not required, no keep-alive or existential-deposit failure path, and the amount moved is the amount read.
  * There is no retry queue and no forced-settlement call.
  * Tests cover edge balances: custody 0, custody below the existential deposit, custody exactly equal to what is owed, owed above custody, a holder account that does not exist, and a fresh pot account.

**The pot after the settlement.** The cleanup splits the pot, with the shorts' payments in it, by its existing rules:

* Every staker gets its share by its alpha over all the alpha the cleanup counts.
* The alpha that is no stake takes its usual share: the protocol's alpha, and on a newer subnet the pool's own alpha. Mainnet's cleanup recycles that share. So the stakers get a part of what the shorts paid, by their part of the counted alpha, and not all of it.
* For a legacy subnet, mainnet's cleanup refunds the owner's lock by a rule that reads the pot: the owner can get what the stakers did not get of the pot, up to what the subnet account holds beyond the pot. A larger pot can raise a refund that was below that, and never above it.

**Weight.** The weight of a page is measured: a line in the shorts it settled, the claims it summed and the longs it paid (a claim is charged as a full long settlement until it has a benchmark of its own: a FILL-IN). It does not grow with the stakers. A page weighs at most its base, the fixed part of each measured weight, and `MaxDissolveSettlementsPerBlock` steps of the costliest kind; the cleanup runs a page only when the block has room for that bound. By the measured weights a step is about 0.9 ms, so a page of 64 is about 60 ms, 1.5% of a block. A subnet with `s` shorts and `l` longs takes `s + 2l` steps: about `(s + 2l) / 64` blocks. Nothing bounds the number of positions of a subnet but the minimum size, their cover and the per-holder limit (section 5; update 37), and nothing needs to. The start costs a few reads and writes, as does a subnet with no position.

Event: `ShortSettledOnDissolution { who, netuid, price, paid, refund }`.

A short's profit from a deregistration it helped cause is `P − q × S_dereg` minus the interest it paid before the dissolution. That is accepted.

## 11. Issuance and accounting

* Minted alpha is counted in alpha issuance, the halving schedule, `root_proportion` and the 21M cap, exactly like other alpha. Shorted alpha stays counted while the short is open.
* **A short can trigger the halving** (update 33). Alpha minted by an open short counts toward the subnet's total alpha supply. The alpha emission of a subnet halves when that supply crosses a halving line: the first line is 10,500,000 alpha. A mint can therefore move the subnet across the line, and the subnet's alpha emission is halved while the short is open. That is allowed.
  * The supply falls again by the alpha that a close or a default buys back and burns. If that takes the supply back under the line, the emission is no longer halved.
  * Residual alpha of a default is never burned. It stays counted in the supply.
* Alpha is minted only by `open_short`. It is burned only by a close or a default buy-back, and only the amount bought. `ResidualAlpha` is never burned. Interest burns TAO, not alpha (update 38).
* **Swap fees** (update 19). The trades a holder makes pay the normal swap fee: the sale of `open_short` and the buy-back of `close_short`. The trade the chain makes for a short pays no swap fee: the buy-back of a default. Interest and the deregistration settlement make no trade.
* Every TAO movement goes through the custody account of its position, which is a sub-account derived from a hash of (side, holder, subnet, opening block).
* **Coldkey swap** (update 24). A swap is refused if the new coldkey has any open lending position, short or long, on any subnet.
  * **At the request.** `announce_coldkey_swap_v2` names the new coldkey in clear. It is refused with `ColdkeySwapDestinationHasLendingPositions`, before the swap fee is taken. The older `announce_coldkey_swap` announces only a hash of the new coldkey, so the chain cannot check it at the request.
  * **When the swap is carried out** (`swap_coldkey_announced`, and the root call `swap_coldkey`). If the new coldkey has any open position, the whole swap stops and reverts: nothing moves, lending or other.
  * Otherwise all positions of the old coldkey move to the new coldkey, in the same transaction as the rest of the swap.

## 12. Parameters

All parameters are sudo-settable. Every change applies in the block of the call (update 25).

| Parameter | Default | Bounds | Setter |
|---|---|---|---|
| `IsShortingEnabled` | false at launch | bool | `set_is_shorting_enabled` |
| `cover_bps` (M) | 40,000 (4×) | 10,000 – 100,000 | `set_short_params` |
| `min_notional` | 10 TAO | 0.1 – 10,000 TAO | `set_lending_params` |
| `apr_bps` | 2,000 (20%) | 1 – 10,000 | `set_lending_params` |
| `yield_margin_bps` (m) | 500 (5 pts) | 0 – 10,000 | `set_lending_params` |
| `rate_cap_bps` | 20,000 (200%) | `apr_bps` – 10,000,000 (100,000% a year; `SPEC-longs.md`, FILL-IN 20) | `set_lending_params` |
| `charge_interval_blocks` | 1,800 | 1 – 7,200 | `set_lending_params` |
There is no per-block work budget (update 35). `max_charges_per_block`, `max_expiries_per_block`, their hard maxima and the call `set_work_budgets` are removed. The block hook runs every charge the draw picks and counts the measured weight of each one it ran (`SPEC-longs.md`, FILL-INs 37 and 40). The per-block step of the debt indexes (section 7) does one fixed step for each subnet that has open positions, so the subnet limit bounds it. The deregistration settlement runs one page a block, of at most `MaxDissolveSettlementsPerBlock` steps (section 10).

Changing a default never rewrites a live chain's stored parameters. A fresh initialisation (mainnet's first upgrade) writes these defaults.

**The start-up step runs at every runtime upgrade** (update 30). It has no version marker and no gate. It writes each launch value only if that value is not stored yet. A later run changes nothing: a setting root has changed, a switch root has turned on, and every position and book stay as they are.

## 13. Extrinsics, events, errors, storage

**Calls** (pallet-lending):

* user calls: `open_short`, `close_short`;
* root calls: `set_is_shorting_enabled`, `set_short_params`, `set_lending_params`. Call index 13, which was `set_work_budgets`, is unused (update 35).

Runtime API views: `params`, `market(netuid)` (pool, spot, the book, `ShortProceedsTotal`, `y`, base rate, and the lift cap room of the longs), `position`, `positions_of`, `quote_open_short`, `quote_close_short`.

**Events:**

* switch and parameters: `IsShortingEnabledSet`, `ShortParamsSet`, `LendingParamsSet`;
* positions: `PositionOpened`, `PositionClosed`, `InterestCharged`, `ShortDefaulted`, `ShortSettledOnDissolution`, `PositionRekeyed` (coldkey swap).

**Errors:**

* `ShortingDisabled`, `DissolutionInProgress`, `SubnetNotInEmission`;
* `PositionExists`, `TooManyPositions`, `NoPosition`;
* `InvalidAmount`, `AlphaSupplyCap`, `SlippageExceeded`;
* `BelowMinNotional`, `CoverageNotMet`;
* `InsufficientBalance`, `CloseInsolvent`, `InvalidParams`, `Overflow`.

**Storage** (pallet-lending):

* `IsShortingEnabled`;
* `ShortParamsStore`, `LendingParamsStore`;
* `Positions` (holder, netuid) → \{`q`, `P`, `C`, `opened_at`, accrual, `charge_by`\}. `charge_by` is the last block of the window of the next charge;
* `HolderPositions`, `TotalPositions`;
* `SyntheticOutstanding[netuid]`, `ResidualAlpha[netuid]`, `ShortProceedsTotal[netuid]`;
* `DebtIndexes[netuid]`, the debt index that interest accrues on (section 7);
* `BlockStartPools[netuid]`, the pool TAO, the pool alpha and the spot price at the start of a block, with that block's number (section 2). It is written every block while a switch is on, and removed at the subnet's dissolution settlement;
* `Schedule`: the charge of every open position, in the window of its next charge, at the place of its ticket (section 7, "The schedule"). It holds nothing else: there is no end to schedule;
* `DissolveProgress[netuid]`: the settlement of a dissolved subnet in progress (section 10): `S_dereg` and the counted alpha frozen at its start, and its stage. In the claim stage it holds the frozen split, the cursor and the sum of the claims so far; in the payment stage the split, the sum of the claims, what the pot can pay and what it has paid. Written at the start of a subnet with positions and removed by its last page.

Runtime constant: `MaxDissolveSettlementsPerBlock`, the most steps of a page (section 10).

pallet-subtensor: no price storage and no settlement storage. The dissolution cleanup starts the settlement once, with the alpha it has counted for the subnet (`on_dissolve`), and then runs one page a block before its staker walk (`dissolution_pending`, `settle_dissolution_page`, `dissolution_page_weight`; section 10). The cleanup phases are not changed. A coldkey swap calls lending at its two points (section 11); its error is `ColdkeySwapDestinationHasLendingPositions`.

## 14. Invariants

Each of these is checked in try-state and in tests.

1. Σ `q` over a subnet's open shorts = `SyntheticOutstanding[netuid]`.
2. Σ `P` over a subnet's open shorts = `ShortProceedsTotal[netuid]`.
3. Custody TAO of each position = its `C + P`.
4. Every open ends with `C + P ≥ M × max(P, q × spot)` for that position, with spot read at the start of the block of the open.
5. No open is refused for the size of the subnet's shorts: a short is bounded only by its own cover (invariant 4) and the alpha supply cap. Invariants 1 and 2 hold after every open, close, default and deregistration settlement.
6. Alpha issuance changes only by `+q` at an open and by `−bought` at a close or default. A close buys all of `q` or nothing. Residual alpha comes only from a default and is never burned. An interest payment never lowers `q` and moves no alpha.
7. Interest charged = TAO that leaves `C` and is burned: custody falls by exactly the interest, TAO total issuance falls by the same amount, and the pool's TAO and alpha do not change. No account is credited. A close is paid from custody only: it takes nothing from the holder's free balance.
8. No position is stored with `C = 0` and interest due; a charge that leaves a position so defaults it.
9. `apr ≤ base ≤ rate ≤ cap` at every accrual.
10. No position is ended by time. A short ends only by its holder's close, a default at a scheduled charge, or the deregistration settlement of its subnet. Every open short of a live subnet has exactly one scheduled charge, in the window of its next charge.
11. A dissolution settles each of its shorts exactly once, on one of the pages of the subnet's settlement, at the `S_dereg` frozen at its start, with `paid + refund = custody`, and never fails. A page does at most `MaxDissolveSettlementsPerBlock` steps, and the cleanup runs at most one page a block. A settlement is in progress only for a subnet being dissolved; no short is left once the longs are summed; the payments of the longs never pass what the pot can pay. After the last page the subnet has no position, no lending book and no record of the settlement.
12. What the shorts pay goes into the subnet's pot, and the cleanup splits the pot by its own rules, which lending does not change. Every staker gets what it gets with no lending, plus its share of the shorts' payments by its alpha over all the alpha the cleanup counts.
13. Parameters are within bounds. A change applies in the block of its call; there is no pending change.
14. Deregistration ranking is identical to mainnet's.

## 15. Not in v2.3

Removed: mint floors, mint gates, the deposit, the minimum pool size, the per-block mint limit, partial close, increase, top-up of collateral, the rate exponent `k`, the settlement retry queue and forced settlement, the 7-day slow price and every other new price average, any change of the deregistration ranking, the rate tightening delay and pending parameters, an interest buy of alpha for the pool (update 38), a pull from the holder's free balance at a close, a price-triggered default, interest at the deregistration settlement, swap fees on the trades the chain makes for lending, the maximum duration with every end by time (update 36), and the open-interest cap of the shorts (update 37).

## 16. Decisions on the writing-time gaps (Jacob, 2026-12-02 UTC)

1. **Default when `P` buys more than `q`:** buy exactly `q`, burn it, refund the leftover TAO to the holder. Replaced on 2026-12-04 by update 28: the leftover TAO goes into the pool.
2. **Expiry slippage:** no slippage bound. Holders who want one close themselves before expiry. Replaced by update 36: there is no expiry.
3. **Work budgets:** sudo-settable, each clamped to a benchmarked hard maximum. Replaced on 2026-12-05 by update 35: there is no work budget.
4. **`IsShortingEnabled` at launch:** false. Sudo switches it on.

## 17. Updates (Jacob, 2026-12-02 to 2026-12-04 UTC)

These updates are applied in the sections above.

1. **No slow price.** The 7-day slow price is dropped. There is no new price average anywhere, and no new price storage in pallet-subtensor. Lending uses the pool's spot price: before the short's own sale for the minimum size and the cover, and block by block for the utilisation and the interest (sections 2, 3, 4 and 7).
2. **Efficient accrual.** Interest is accrued with per-subnet running sums, with no work per position per block (section 7).
3. **Deregistration settlement price.** `S_dereg` is the frozen `SubnetMovingPrice`, the price that the deregistration ranking reads (section 10).
4. **Expiry.** Unchanged: an automatic full close with no slippage bound. Holders should close before expiry with their own limit (section 9). Update 12 changes what happens when the full close cannot be paid.
5. **Cap.** No new rule. The cap is shared by every short on a subnet, and 1% is the size of the experiment at launch (section 5). Replaced by update 37: there is no open-interest cap.
6. **Deregistration ranking and emission.** The ranking code and the emission code are unchanged from `main`, with a diff of zero. The emission of a subnet can still change through its alpha supply: see update 33.
7. **No top-ups (2026-12-02 14:14 UTC).** `add_collateral` and its event `CollateralAdded` are removed. Collateral is fixed at open. Interest is still charged from `C` (sections 4, 6 and 7); update 16 changes what the interest does.
8. **Longs (2026-12-02 12:58 UTC).** Longs are added to the same pallet and the same runtime upgrade, behind their own sudo switch `IsLongingEnabled`, which starts off. `SPEC-longs.md` specifies them. Nothing in the rules of a short changes. Shorts and longs share the per-holder position limit, the work budgets (removed by update 35), the interest and expiry indexes, the debt index of a subnet (it also carries the rate sums of the longs) and the deregistration settlement call. Invariant 12 is stated for a subnet with no open longs. The collateral of a long is ordinary alpha in the split of the pot: it gets the share staked alpha gets, and the long's debt is deducted from that share (`SPEC-longs.md` section 10; updates 11 and 13).
9. **One settlement, in one block (2026-12-02).** Lending's part of a dissolution is atomic. One call settles every short and every long, in the block the cleanup reaches it. There is no batch (`settlement_batch_size` and its hard maximum are removed), no share that waits and no progress record. The full measured weight is charged. Mainnet's own cleanup loop is not rewritten (section 10). Replaced by update 39: the settlement runs in pages, one a block.
10. **Dust interest of a long (2026-12-02).** The fee alpha of an interest sale that cannot be settled for the block author goes into the pool, and the sale stands. Shorts are not affected. Replaced by update 19: an interest sale pays no swap fee, so the rule has no use.
11. **What the positions owe goes into the pot (2026-12-02).** The settlement walks no staker and pays no staker. What the shorts pay goes into the subnet's pot, and mainnet's existing staker walk pays the pot as it does today; the alpha that is no stake takes its usual share. This replaces the rule that the shorts' payments go to the stakers alone, and the rule that the owner refund equals that of the same subnet with no lending (section 10, invariant 12). The reason is weight: to find the stakers of one subnet the chain reads about 300,000 stake rows on mainnet, which is more than a block.
12. **Expiry is all or nothing (2026-12-03).** The 7-day maximum duration stays. At expiry the chain does a normal full close, exactly like a close by the holder: it buys back all of the shorted alpha, or nothing. It writes off no residual alpha at an expiry; the partial buy-back with a write-off is removed. If the full close cannot be paid, the short stays open, its rate goes to the rate cap, and the chain retries the full close until it goes through or the short defaults by the normal default of section 8 (section 9). Jacob did not state these parts; each is the simplest choice and is written into section 9:
    * The retries run at the short's scheduled interest charges: every `charge_interval_blocks` on its own grid, within `max_charges_per_block` (the grid is replaced by update 34 and the budget is removed by update 35). There is no new schedule and no new parameter. The charge runs first; a charge that defaults the short has no retry.
    * The interest up to the expiry block is charged at the short's own rate, at the failed expiry. The rate cap applies from the next block.
    * A failed expiry never defaults the short by itself. Only a scheduled charge does.
    * A close that fails for any reason makes the short overdue, not only a short under water.
    * A short stays overdue until it ends, also if sudo raises the duration. The holder can still close it.
    * The stored position has a new field, `overdue`. `ShortExpired` no longer has `residual_alpha`. A new event, `ShortOverdue`, marks the failed expiry.
13. **Deregistration share of a long (2026-12-03).** The share of a long is computed on the pot with the lifted TAO of the subnet's longs in it, and the long's own debt is then deducted (`SPEC-longs.md` section 10, decision 23). The settlement of the shorts is not changed.
14. **Close is custody-only (2026-12-03).** A close is paid from `P + C` and from nothing else. There is no pull from the holder's free balance. If buying `q` back costs more than `P + C`, the close is refused, all or nothing, and the short stays open until the price drops or `C` runs out. There is no price-triggered default (section 6).
15. **Interest `C` could not cover is forgiven at close (2026-12-03)** (section 6).
16. **Short interest buys and burns alpha (2026-12-03; replaced by update 38: interest is burned as TAO).** Short interest no longer burns TAO. The interest taken from `C` buys alpha from the subnet's pool and that alpha is burned. `q` is not reduced by it. If the buy fails, the interest is treated as paid anyway, with no retry state (section 7). Jacob did not state these parts; each is the simplest choice:
    * When the buy fails, the TAO goes into the pool's reserve with no alpha out. It is not burned and not kept in custody.
    * `InterestCharged` now reports `tao` and `alpha_burned` in place of `burned`.
17. **Default (2026-12-03).** A short defaults only at a scheduled charge that leaves `C = 0` with interest due. `P` buys back as much of `q` as it can, the bought alpha is burned, and the rest of `q` becomes residual. If the buy-back trade fails, the locked TAO is sent into the subnet's pool at once, the alpha that was not bought becomes residual, and nothing is refunded to the holder. The path that refunded custody to the holder on a failed buy is removed (section 8). Jacob did not state these parts; each is the simplest choice:
    * The rule of section 16, point 1 stays: when `P` buys all of `q`, the leftover TAO goes back to the holder. Replaced by update 28.
    * TAO that a buy of less than `q` could not spend goes into the pool too, with no refund.
    * `ShortDefaulted` has a new field, `tao_to_pool`.
18. **The approximation of the interest across rate levels stays as it is (2026-12-03)** (section 7, "How accrual is computed").
19. **The trades the chain makes for lending pay no swap fee (2026-12-03).** Interest, default, expiry and settlement use a fee-free swap. The dust-fee rule of update 10 is removed. The opens and closes of a user pay the normal fee (section 11). Jacob did not state these parts; each is the simplest choice:
    * The interest buy inside a holder's `close_short` is a trade of the chain: no fee. The buy-back of that close pays the fee.
    * The chain's close at an expiry, and at a retry of an overdue short, pays no fee.
20. **Check-ups (2026-12-03; the grid is replaced by update 34).** Check-ups stay on the fixed grid of each position, `opened_at + n × charge_interval_blocks`. At a check-up, a short that has not expired pays normal interest; an expired short is closed if that is possible, and pays the top rate if it is not; a short with no collateral left defaults (section 7). In the code the charge of an overdue short runs first, at the top rate, and then the close: the result is the same.
21. **One expiry queue (2026-12-03; the order inside a block is restated by update 34 and FILL-IN 32).** Expiries run in one queue across shorts and longs, oldest `opened_at` first. Shorts no longer go first (section 9). Jacob did not state these parts; each is the simplest choice:
    * Of a short and a long opened in the same block, the short is taken first.
    * Each side keeps its own duration. A position that is not due does not hold up a due position of the other side.
22. **Dissolving subnet (2026-12-03).** Closes are refused on both sides, and the deregistration settlement charges no interest at all: the interest that accrued since the last charge is simply not paid. Shorts pay into the pot first, and then the collateral of the longs splits the pot like stake (section 10; `SPEC-longs.md` section 10).
23. **Both sides, and the limit (2026-12-03).** One coldkey may hold a long and a short on the same subnet. The per-holder limit stays at 32 positions (section 3).
24. **Coldkey swap (2026-12-03).** A swap is refused at the request if the new coldkey has any open lending position. When the swap is carried out, a new coldkey with any open position stops the whole swap, which reverts. Otherwise all positions move from the old coldkey to the new one (section 11). Jacob did not state these parts; each is the simplest choice:
    * A swap of a coldkey to itself moves nothing and is admitted, as before.
    * The older `announce_coldkey_swap` hides the new coldkey behind a hash. It cannot be refused at the request, and is refused when it is carried out.
25. **Sudo parameter changes all apply at once (2026-12-03).** The rate tightening delay is removed: `PendingLendingParams`, `rate_delay_blocks`, the event `LendingParamsScheduled` and the pending logic are gone. The upper bound of `rate_cap_bps` is 10,000,000 (100,000% a year); the default stays 20,000 (200%). The other bounds are unchanged (sections 7 and 12).
26. **Staker yield (2026-12-03).** `y = 2 × root_proportion`, a simple approximation of staker yield chosen on 2026-12-03, for shorts and for longs. It replaces the yield measured from the last block's emission. The base rate is unchanged: `min(max(apr, y + m), cap)` (section 7). `y_bps` is rounded to the nearest bps: this part Jacob did not state.
27. **Choices kept as coded (2026-12-04).** Updates 12 to 26 list choices that Jacob had not stated. Jacob reviewed them and decided on 2026-12-04 UTC to keep each of the choices below as it is coded. No code changed with this update.
    * **An interest buy that cannot be spent** (update 16; section 7). When the pool does not take the interest buy, the TAO goes into the pool's reserve with no alpha out. Moot since update 38: interest makes no buy.
    * **A default that buys a part of `q`** (update 17; section 8). TAO that the buy-back could not spend goes into the pool, with no refund.
    * **The overdue short** (update 12; section 9). Every rule stays as coded:
        * the retries run at the short's scheduled charges, on its own grid, within `max_charges_per_block` (the grid is replaced by update 34 and the budget is removed by update 35);
        * the interest up to the block of the failed expiry is charged at the short's own rate, and the rate cap applies from the next block;
        * a failed expiry never defaults the short by itself;
        * a close that fails for any reason makes the short overdue;
        * the short stays overdue until it ends, also if sudo raises the duration, and the holder can still close it;
        * with the launch settings the first retry is in the expiry block (no longer so: update 34 and FILL-IN 33);
        * the stored field `overdue`, the event `ShortOverdue` and `ShortExpired` without `residual_alpha`, with no migration;
        * the work budgets are not changed: a failed expiry counts as one expiry, and a retry is part of its scheduled charge (the budgets are removed by update 35);
    * **The expiry queue** (update 21; section 9). Of a short and a long opened in the same block, the short is taken first.
    * **The deregistration settlement** (updates 9 and 11; section 10). It has no hard weight limit. It stays one call, and its measured weight is charged in full. Replaced by update 39: each page is bounded, and the cleanup runs one a block.
    * The decisions of the same day on longs are in `SPEC-longs.md`, decision 35.
28. **A default refunds nothing (2026-12-04).** Decided by Jacob on 2026-12-04 UTC. On a default of a short, when `P` buys back all of `q` with TAO to spare, the leftover TAO goes into the pool: it is credited to the subnet's pool TAO (`SubnetTAO`). It is not refunded to the holder. This replaces section 16, point 1 and the first choice listed under update 17 (section 8).
    * It applies to the default path only: a scheduled charge that leaves `C = 0` with interest still due.
    * A close by the holder and the chain's close at an expiry or at a retry are not changed: they still refund the rest of `P + C` to the holder.
    * `ShortDefaulted.tao_to_pool` reports the leftover. The event has no new field.
29. **A short's buy-back pays a safety margin (2026-12-04).** Decided by Jacob. The buy-back no longer searches, and a short fill is no longer forgiven. The chain prices `q` with the pool formula rounded up, then pays `ceil(cost × (1 + 1/1,000,000))` from custody and runs one swap. Alpha above `q` stays in the pool. It is not returned to the holder. The refund is what custody held minus that payment. If the swap still returns less than `q`, the close is refused with `BuyBackUnderfilled` and nothing is kept. If custody cannot pay the margined amount, the close is the existing insolvent close: `CloseInsolvent` for a holder or an expiry, and a default buys what its proceeds can. There is no second path for a short that can pay the formula but not the margin. Fill-in, awaiting Jacob: the fraction is one millionth. The stress test ran 3,004 real swaps, from tiny pools to a pool priced at 50,000 TAO per alpha, at quote weights 1%, 50% and 99%, with and without the swap fee. The worst shortfall without the margin was 0 rao, so one millionth is already more than ten times any miss that search produced. A larger fraction, up to 0.1%, would not remove any further code: the dust allowance and the second deposit of missing alpha are already gone, and a short that cannot pay the margin uses the existing insolvent close. One millionth still rounds a 1 rao cost up to 2 rao. A close whose buy-back costs less than the existential deposit (500 rao) still empties custody in one withdrawal and splits it, so the cost is not left behind to be dusted. Approved by Jacob on 2026-12-04: a long's interest sale that misses still counts as paid, and there is no second sale. The alpha offered goes into the pool. That rule is not the short's margin.
30. **The start-up step has no version gate (2026-12-04).** Decided by Jacob. The start-up step of the pallet ran once, behind a storage-version marker. On the upgrade that adds the pallet to a running chain, the chain stores that version before the upgrade hooks run, so the step read "already set up" and wrote nothing (audit finding M1). The marker and the gate are removed. The step runs at every runtime upgrade (section 12). How a second run is made harmless is `SPEC-longs.md`, FILL-IN 9.
31. **The checks of an open read the start of the block (2026-12-04).** The minimum size, the cover and the open-interest cap (removed by update 37) of a short read the spot price and the pool TAO as they were at the start of the block, and not the live pool (sections 2 to 5). The attack this stops: buy alpha, open a short on the pumped pool in the same block, and sell the alpha back. A test runs it, and the checks do not move. The parts that were not stated are fill-ins, awaiting Jacob, in `SPEC-longs.md`:
    * FILL-IN 10: the record is made by the block hook, and only while a switch is on. The other way, a record at the first use in a block, comes after a pump of the same block.
    * FILL-IN 11: the cap is on the pool TAO of the start of the block, less the proceeds of the open. Moot since update 37: there is no cap.
    * FILL-IN 12: a quote reads the pool as it is when the quote runs.
32. **An amount that does not fit refuses, or takes the safe path (2026-12-04).** Decided by Jacob. A computation of interest, headroom or cover that overflows refuses the open, or takes the path that is safe for the pool. It never reads as zero. For a short this adds one case: the interest of a short far under water, at a spot price above about 2^52 TAO per alpha, is the rate cap and not the base rate. The setter of the rate cap is bounded at 10,000,000 bps (section 12). The list of what was checked and the reason for the bound are `SPEC-longs.md`, FILL-IN 20 and FILL-IN 21.
33. **Shorts are allowed to trigger the halving (2026-12-05).** Decided by Jacob on audit finding M4. Alpha minted by an open short counts toward the subnet's total alpha supply. A mint can move the subnet across the halving line, at 10,500,000 alpha, and the subnet's alpha emission is then halved while the short is open. That is left as it is: no code changed with this update. Sections 2 and 11 say so plainly. They said before that emission does not change, which was true of the emission code and not of what it pays.
34. **Charges and ends at a random block (2026-12-05).** Decided by Jacob. Goal: no one can time a price pump against the chain's forced buy-back, or time a default. One rule, with one shared helper, for the interest charges and for the 7-day end, of shorts and of longs: **once in a window, at a random block, decided at that block.**
    * **The rule.** At each block inside a window, using the hash of the parent block, mixed with the position's id and the window, the position fires with probability one over the blocks left in the window, this block included. It fires exactly once in the window, every block is equally likely, and it has fired by the window's last block. Nothing about the chosen block is stored or computable ahead of time on chain.
    * **Interest.** The fixed grid of each position is replaced by one charge in every window of `charge_interval_blocks` (1,800), at a random block of the window. Interest accrues per block from running sums, so the amount of a charge is everything owed since the charge before. Defaults still happen only at a charge. The retries of an overdue short still ride on charges. Section 7.
    * **The 7-day end.** Nothing during the first 7 days. Day 8, the next day of blocks, is the window: the chain's automatic full close is at a random block of it. A short is always closed by the end of day 8. Holders that want their own price limit close before day 7 ends: before that they are in control, after that they accept the risk. Section 9.
    * **Accepted by Jacob:** the author of the previous block sees its hash first and could grind it, and that is not an issue; holders cannot know their exact end; random firing can put several charges in one block, which evens out statistically and is better overall.
    * This update replaces update 20 where it says that check-ups stay on the fixed grid of each position, the order "oldest `opened_at` first" of update 21 inside one block, the sentence of section 9 that people can time trades around a known expiry block, and the rule kept on 2026-12-04 that the first retry of an overdue short is in its expiry block. It answers the review finding that the chain's forced buy-back has no price bound: the buy-back still has no bound, and no one can know its block.
    * No emission code changed. `spec_version` stays 500: the branch is not released.
    * **Every rule that Jacob did not state is a fill-in.** They are FILL-INs 26 to 36 in `SPEC-longs.md`, section 20: how the hash is mixed (26); how the charge windows are laid out (27); a position opened in the middle of a window (28); how the end window is cut (29); a change of a duration or of the interval (30); the per-block budgets as the guard of a block (31; its budget parts are replaced by update 35); the order inside a block (32); a retry and the random end (33); how longs follow the rule (34); the names in storage, in the views and in `btcli` (35); the weights (36).
35. **No per-block budget (2026-12-05).** Decided by Jacob on 2026-12-05 UTC: "no per-block budget: every position the draw picks in a block is processed in that block; this removes the ticket-grinding crowd-out attack." It applies to charges and ends, of shorts, of borrows and of buying longs.
    * **The rule.** Every position whose ticket is on the arc of a block is processed in that block. So is every position left at the last block of its window, and every position in a window that has ended. Nothing waits for a later block because a block is full.
    * **The attack it removes.** The ticket of a position can be worked out before it is opened. With a budget, a trader could open more positions than the budget with tickets just before a victim's. When the victim's coin fired, those positions used up the budget, and the victim was pushed to the end of its window and then to a block anyone could compute, where its forced buy-back could be sandwiched. Without a budget the victim's block depends only on its own ticket and the block hashes: the positions next to it fire with it and change nothing.
    * **Removed.** `max_charges_per_block`, `max_expiries_per_block`, the stored `WorkBudgetsStore`, the call `set_work_budgets` (call index 13 is left unused), its benchmark and its weight, the runtime constants of the hard maxima, the `budgets` field of the `params` view, and `btcli lending set-work-budgets`. The upgrade removes the stored value (FILL-IN 38).
    * **Kept as it is.** The random block of each window, the shared windows, the random end in day 8, the ends before the charges, the order inside a block, the retries, and longs following the same rule.
    * **The cost.** Nothing bounds the work of a block in advance. The hook declares, after the work, the measured weight of every charge and end it ran (FILL-IN 40). A block where many positions fire together, or the block after a root cut of a duration, can be heavy (FILL-IN 37).
    * This update supersedes section 16, point 3, the budget parts of FILL-INs 30, 31 and 36 in `SPEC-longs.md`, and invariant 10's backlog. Every rule that Jacob did not state is a fill-in, awaiting Jacob: FILL-INs 37 to 42 in `SPEC-longs.md`, section 20.
    * `spec_version` is not changed by this update.
36. **Positions never end by time (2026-12-07).** There is no maximum duration and no expiry, for shorts, borrows and buying longs alike. A position ends only by its holder's close, a default at a scheduled charge, or the deregistration settlement of its subnet.
    * **Removed.** The end window and the end lane of the schedule, the chain's close of a short at its end, the overdue state of a short (the stored field `overdue`, its rate at the cap and its retries), `max_short_duration_blocks` and its bounds, the events `ShortExpired`, `ShortOverdue`, `LongExpired`, `BuyLongExpired` and `CollateralReturnRefused`, the views' `ends_from` and `ends_by`, and the weights and benchmarks of the ends.
    * **Kept.** The random charge of section 7, once in every charge window, is the only work the chain schedules on a position. `max_long_duration_blocks` stays only as the horizon of the interest headroom of a long's dump cover (`SPEC-longs.md`, section 4); it ends nothing.
    * This update supersedes section 9 as it stood, update 12, the end parts of updates 21 and 34, the ends of update 35, invariant 10 as it stood, and section 16, point 2.
    * `spec_version` is not changed by this update.
37. **No open-interest cap on the shorts (2026-12-07).** A short is bounded only by its own cover (section 4) and the 21M alpha supply cap. No check of an open reads the other shorts of the subnet.
    * **Removed.** `max_short_share_bps` and its bounds from `ShortParams`, the error `ShortInterestCapExceeded`, and the short `cap_room` of the `market` view. The open has nine checks (section 3).
    * **Kept.** `ShortProceedsTotal` as the book of the proceeds of a subnet's open shorts (invariant 2), with every path that keeps it: open, close, default and deregistration settlement. The lift cap of the longs, its view `long_cap_room` and `LongInterestCapExceeded` are not changed (`SPEC-longs.md`, section 5).
    * This update supersedes section 5 as it stood, update 5, the cap part of update 31 and FILL-IN 11, and invariant 5 as it stood.
    * `spec_version` is not changed by this update.
38. **Short interest is burned as TAO from the deposit (2026-12-07).** The interest of a short is taken from its collateral `C`, as before, and burned: the TAO leaves custody and total issuance. It no longer buys alpha from the pool, and no TAO goes into the pool's reserve.
    * **Why.** A charge no longer trades, so it cannot move the price, cannot be sandwiched and cannot fail for want of a pool that trades. The same rule already applies to the interest of a long, whose sale pays TAO that is burned (`SPEC-longs.md`, section 7).
    * **Kept.** The amount and the rate: everything owed since the last accrual, charged from `C` only, at the flat base rate with its floor `apr_bps`, the utilisation step and the cap (section 7). The default at a charge that leaves `C = 0` with interest due (section 8). The forgiveness at a close (section 6).
    * **Removed.** The interest buy of alpha, its path into the pool when the buy fails, and the field `alpha_burned` of `InterestCharged`.
    * **Not built.** No adaptive rate, no second rate lane, no labels on stake and no new rate rule.
    * This update supersedes update 16 and its first choice under update 27, the interest parts of update 19, and invariants 6 and 7 as they stood.
    * `spec_version` is not changed by this update.
39. **The deregistration settlement runs in pages (2026-12-07).** Decided by the owner: no cap on the positions of a subnet; the settlement is paged across blocks with a bounded number of steps a block. Every position settles at the price frozen when the settlement started, and nothing is lost or paid twice (section 10).
    * **The rule.** The cleanup starts the settlement when it has counted the subnet's alpha, and then runs one page a block before its staker walk, which pays no staker until the last page. A page does at most `MaxDissolveSettlementsPerBlock` steps. Shorts are settled first, each once, at the frozen `S_dereg`. The longs are settled in two passes on one split frozen when the last short is settled: the claims are summed, then every long is paid by the same factor, and each long is removed only when it is paid.
    * **Added.** The storage `DissolveProgress`, the runtime constant `MaxDissolveSettlementsPerBlock`, and the lending hooks `dissolution_pending`, `settle_dissolution_page` and `dissolution_page_weight`. A coldkey swap during the claim pass corrects the sum of the claims, so each long is counted once.
    * **FILL-INs, awaiting Jacob.** The batch size: 64 steps in the runtime, about 60 ms of a 4 s block by the measured weights. That every open, close and charge of a dissolving subnet stays refused until the last page (today each checks `is_dissolving`). That no interest is charged at the settlement. The weight of a claim, charged as a full long settlement until it has a benchmark of its own.
    * This update supersedes update 9 and the settlement part of update 27, the one-call parts of section 10 and invariant 11 as they stood.
    * `spec_version` is not changed by this update.
