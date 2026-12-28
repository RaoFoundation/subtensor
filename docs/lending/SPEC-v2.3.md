---
title: "Synthetic-mint shorts: spec v2.3"
description: "Normative specification of the shorts-only lending pallet: prices, cover, the open-interest cap, interest, default, expiry and deregistration settlement."
---

# Synthetic-mint shorts: spec v2.3

Status: design decided by Jacob on 2026-12-01, with the updates of 2026-12-02 to 2026-12-04 UTC (section 17) applied in the text. This spec stands alone. It replaces every earlier lending spec (v2.0 to v2.2) for the rewrite from `main`. It covers shorts only. Longs were removed from this spec on 2026-12-01; they are specified in `SPEC-longs.md` (2026-12-02 UTC) and ship in the same runtime upgrade behind their own sudo switch.

All times are in blocks (12 s each, 7,200 a day). All amounts are in rao (1 TAO = 10^9 rao). "Sudo" means a root-origin call.

## 1. What a short is

A short lets an account bet that a subnet's alpha price will fall.

* At open the chain **mints** `q` new alpha and **sells it into the subnet's pool** with the normal swap (fees included). The sale's TAO, the proceeds `P`, is locked in a custody account for the position.
* The holder also locks collateral `C`, in TAO, in the same custody account.
* The short owes `q` alpha. It pays interest on its opening TAO value `P` (update 47). The interest is taken from `C` and is burned as TAO (update 37). The pool is not touched, and `q` is not lowered.
* Everything a short pays after its open comes out of its custody account: `P` and `C`. The chain never takes TAO from the holder's free balance.
* The short ends in one of four ways, and each one retires the debt:
  * **close**: the holder buys `q` back;
  * **expiry**: the chain closes it after the maximum duration;
  * **default**: the collateral is gone;
  * **deregistration**: the subnet is dissolved.

A short settles at a slow average of the real cost of buying its alpha back, not at a price a trade in the removal block can move. An ordinary short whose proceeds exceed that cost keeps the difference.

Notation:

| Symbol | Meaning |
|---|---|
| `q` | alpha the short minted and owes |
| `P` | TAO proceeds of the mint's sale, locked |
| `C` | collateral TAO, locked |
| `spot` | the spot price of the subnet's pool, in TAO per alpha (section 2) |
| `T` | live pool TAO of the subnet (`SubnetTAO`) |
| `M` | cover multiple, `cover_bps / 10,000` |

## 2. Prices: spot inside lending, a slow cover price, a slow buy-back average for deregistration settlement

Lending adds `ShortSettlePrice`, an average of unclamped spot price, and `ShortSettleAlpha`, an average of `SubnetAlphaIn`, used only for the dissolution settlement of shorts. It also adds `ShortSlowPrice`, a separate slow average used only for short cover at open (update 42). It adds no price storage to pallet-subtensor.

* **Spot** is the price of the subnet's pool, as the swap reports it. Inside lending, spot is the price for:
  * the minimum size (section 3), read at the start of the block of the open.
  * Spot is **not** the price short interest is charged on (update 47): interest uses the opening TAO value `P`.
* **Cover** (section 4) uses `max(start-of-block spot, ShortSlowPrice)` (update 42).
* **The start of a block** (update 31). The checks of an open read the spot price and the pool TAO as they were at the start of the block: after the chain's own block step, before any extrinsic of the block and before lending's own trades of the block. A buy or a sale earlier in the same block does not move them. The chain records them once per block for every live subnet, while any switch of the pallet is on.
* **`ShortSlowPrice`** (update 42, update 48) is lending-owned, per subnet, half-life 25 blocks (~5 minutes): `next = a * spot + (1 - a) * old` with `a = 1 - 2^(-1/25)` ≈ 0.02735. It is seeded from the live spot the first time the block hook visits a subnet, never mid-block after trades. It is stepped every block for every active trading subnet, independent of the lending switches and of whether the subnet has positions. It is not `ShortSettlePrice` and not `SubnetMovingPrice`.
* **`ShortSettlePrice`** is the price for the deregistration settlement (section 10). It is seeded from the live pool spot and then stepped with the same factor as `SubnetMovingPrice`. `SubnetMovingPrice` remains the price that `get_network_to_prune` ranks on; lending does not write it and no longer seeds settlement from it (update 41).
* **The deregistration ranking and the emission code do not change.** `get_network_to_prune` and the emission code stay exactly as on mainnet `main`. The diff to them must be zero.
* **A short can change the emission of its subnet, through the alpha supply** (update 33). The emission code reads the subnet's total alpha supply. Alpha minted by an open short counts toward that supply (section 11). So an open short can move the subnet across a halving line, and the subnet's alpha emission is then halved while the short is open.

## 3. Who can open, and how much

`open_short(netuid, q, collateral, min_tao_out)` locks free TAO as `C`. `open_short_with_root_stake(netuid, q, collateral, min_tao_out, hotkey)` locks `C` of the caller's root stake on `hotkey` instead (update 54); custody then holds `P + L` only. Both check, in this order:

1. `IsShortingEnabled` is true, and the chain recorded the subnet's pool at the start of this block (section 2). Otherwise `ShortingDisabled`. The chain keeps the record only while a switch of the pallet is on, so no short opens in the block in which the first switch is turned on (`SPEC-longs.md`, FILL-IN 10).
2. The subnet is not being dissolved. Otherwise `DissolutionInProgress`.
3. The subnet is not root and has done `start_call`, so `FirstEmissionBlockNumber` exists. Otherwise `SubnetNotInEmission`. `SubnetMechanism == 0` is refused with `StableSubnetNotAllowed`: no shorts, walk-away longs or buying longs open on any stable one-for-one pool. The settlement average needs an emission step to advance after it seeds from spot, so opens still require start_call. Subtoken enablement and registration-allowed are not admission conditions. A subnet with no start-of-block pool record, including one that does not exist, cannot open a position.
4. The caller has no open short on this subnet. One short per coldkey per subnet; otherwise `PositionExists`. The caller is also within the per-holder position limit: 32 positions, shorts and longs together; otherwise `TooManyPositions`. A long on the same subnet does not block a short: one coldkey may hold one of each.
5. `q > 0` and the mint keeps alpha issuance within the 21M cap. Otherwise `InvalidAmount` / `AlphaSupplyCap`.
6. The simulated sale pays at least `min_tao_out`. Otherwise `SlippageExceeded`.
7. **Minimum size:** `q × spot ≥ min_notional`, default **10 TAO**, with spot read at the start of the block. Otherwise `BelowMinNotional`.
8. **Open-interest cap** (section 5). Otherwise `ShortInterestCapExceeded`.
9. **Cover** (section 4). Otherwise `CoverageNotMet`.
10. The caller can pay `C`. Otherwise `InsufficientBalance`.

Then the chain mints `q`, sells it, locks `P` and `C` in custody, records the position and schedules its first interest charge (section 7). Event: `PositionOpened { who, netuid, q, proceeds, collateral }`.

There is no minimum pool size, no per-block mint limit, no deposit, no increase and no age gate. When shorting is switched off, only new opens stop. Close, interest, default, expiry and deregistration settlement all keep working.

## 4. Cover

Each position must satisfy, at open:

`C + P ≥ M × max(P, q × p_cover)` with `M = 4` (`cover_bps = 40,000`) and `p_cover = max(start-of-block spot, ShortSlowPrice)` (update 42).

* The start-of-block spot is read as in section 2 (update 31). The short's own sale lowers the live price, and a trade earlier in the same block moves it. The short is held to `p_cover`, not to a price that it or anyone made inside the block.
* `ShortSlowPrice` stops a dump in a prior block from cutting the collateral of an open in the next block: the slow price still reflects the higher history until it decays (half-life 25 blocks).
* The right side is rounded up, and `q × p_cover` is rounded down before the max.
* The check uses the position's own numbers only. There is no whole-book rule.
* On a pool, the sale pays less than `q × spot` (slippage and the fee), so with a steady price `q × p_cover` is the larger term. `P` stays in the rule: the cover is never below `M × P`, so the proceeds of a sale can never be the whole cover of the short.
* Cover is checked only at open. `C` is fixed at open: there is no top-up. Interest charges reduce `C`, and a short whose `C` runs out defaults (section 8).

## 5. Open-interest cap

> **Update 48 (2026-12-14):** for shorts the cap counts each short's protected opening principal `B = max(P, floor(q x ShortSlowPrice at open))` (book `ShortCapPrincipalTotal`) plus `L`, instead of `P` plus `L`. The share and the same-block reservation are unchanged. **Update 49** sets the pool denominator (below). The text below describes the rule before update 48; read `P` as `B` where it counts toward the cap.

Each subnet keeps `ShortProceedsTotal[netuid]` (Σ `P` over open shorts) and `ShortLiftTotal[netuid]` (Σ `L` over open shorts; zero for every minted short). A new open is refused if

`ShortCapPrincipalTotal + ShortLiftTotal + ShortClosedCountedThisBlock + B_new + L_new > max_short_share_bps / 10,000 × T_after`

* `B_new` is this open's protected principal; `L_new` is its lifted TAO (zero for a minted short).
* `ShortClosedCountedThisBlock` is the `L + B` of shorts that closed earlier in **this** block (update 45 / 48). It is cleared at the start of the next block.
* `T_after` is the **smaller** of (a) the pool TAO at the start of the block, left unchanged, and (b) the actual live pool TAO after the funding and sale (update 49). `P` and `L` leave the live pool once and are not also subtracted from the start snapshot.
* The default for `max_short_share_bps` is **100 (1%)**. It is sudo-settable (section 12).
* **The counted amount is lifted TAO plus protected principal** (updates 44 and 48). The cap is not on pool alpha.
* **The share can be above 100%** (update 36). On a calm block the live side after the op is the smaller balance, so a share of `s` still lets the shorts take at most about `s / (1 + s)` of start-of-block TAO when `B ≈ P` and there is no lift: 1% of it at the default, half of it at 10,000 bps (100%), ten elevenths at 100,000 bps (1,000%). So 100% is still a cap. The largest value root can set, 4,294,967,295 bps, is no cap: it would bind only when the shorts hold 429,497 times the TAO the pool has left (`SPEC-longs.md`, FILL-IN 43).

The open books use stored `P` and `L`, not current value, so they do not creep as the price moves:

* `+P` and `+L` on open;
* `−P` and `−L` on close, expiry, default and deregistration settlement, with that same `L + P` added to `ShortClosedCountedThisBlock` until the next block (update 45).

The entries are removed when the subnet's lending record is dropped.

**Math (50/50 constant-product pool, ignoring fees).** Selling the minted alpha into the pool takes `P` out of it, so `T_after = T0 − ΣP` and the cap is `ΣP ≤ s × (T0 − ΣP)`, that is `ΣP ≤ T0 × s / (1 + s)`. Spot scales with `T²`, so:

| `s` | `ΣP` at most | Pool TAO after | Spot after | Spot drop |
|---|---|---|---|---|
| 1% (default) | `T0 / 101` | `0.990 T0` | `0.980 ×` | about 2% |
| 50% | `T0 / 3` | `2/3 T0` | `0.444 ×` | about 56% |

A same-block pump does not enlarge a short: the cap reads the pool TAO of the start of the block (update 31). A pump that is still in the pool when the next block begins counts from that block.

The cap is shared by every short on a subnet. One short can fill it and keep the others out until it ends. At launch, 1% is the size of the experiment. Sudo raises it later.

## 6. No top-up, and close

* **There is no top-up** (update 7 of section 17). Collateral is fixed at open. A position is opened, and then it is closed in full, expires, defaults or is settled at deregistration. There is no withdrawal of `C` or `P`, ever. `C` only falls, by the interest charged from it.
* **A close is paid from custody only** (update 14): the proceeds `P` and the collateral `C`. The chain never takes TAO from the holder's free balance for a close.
* **Close** `close_short(netuid, max_tao_in)` closes the **whole** position. There is no partial close. Steps:
  1. Settle accrued interest from `C` (section 7). Interest that `C` cannot pay is **forgiven** at a close (update 15).
  2. Buy exactly `q` alpha back from the pool with the normal swap (fees included), paying from `P` first and then `C`. Refuse with `SlippageExceeded` if the cost is above `max_tao_in`, and with `CloseInsolvent` if `P + C` cannot pay it.
  3. **Burn** the `q` bought. Alpha issuance and `SyntheticOutstanding` fall by `q`.
  4. Refund what is left of `P + C` to the holder. Remove the position, its interest schedule and its expiry entry, and lower `ShortProceedsTotal` by `P`.
  Event: `PositionClosed { who, netuid, alpha, cost, refund }`.
* **The close is all or nothing.** A refused close changes nothing: no interest is taken and nothing is bought. The short stays open until the price falls far enough for `P + C` to pay for all of `q`, or until `C` runs out (section 8).
* **There is no price-triggered default.** A price above what `P + C` can pay does not end a short. Only a scheduled charge that leaves `C = 0` with interest still due does (section 8).
* A close is refused with `DissolutionInProgress` while the subnet is being dissolved (section 10).

## 7. Interest

**Base rate.**

`base = min(max(apr, y), cap)`

with short `apr_bps` = **18%** and short `rate_cap_bps` = **200%** at launch. Walk-away and buying longs use the same rule with their independent `LongParams.apr_bps` and `LongParams.rate_cap_bps`, both **18%** at launch. The long cap therefore keeps the long rate at 18% until root raises it (**FILL-IN**). The stored `yield_margin_bps` remains in `LendingParams` for storage/API compatibility but is ignored by both formulas; its stored value is not reset. `min_notional` and `charge_interval_blocks` remain shared.

`y` is a simple approximation of the subnet's staker yield. Shorts and longs each have their own multiplier on root proportion (Jacob, 2026-12-10; re-confirmed 2026-12-11 for `release-505`):

`y_short = X_short × r`, in bps: `y_short_bps = X_short × r × 10,000`

`y_long = X_long × r`, in bps: `y_long_bps = X_long × r × 10,000`

* `r` is the subnet's root proportion, the chain's own `root_proportion(netuid)`: `w × T_root / (w × T_root + alpha issuance of the subnet)`, with `w` the TAO weight and `T_root` the TAO on the root subnet. It is a fraction from 0 to 1.
* `X_short` and `X_long` are sudo-settable storage values (`ShortYieldPerRootProportion`, `LongYieldPerRootProportion`), each defaulting to **2** (today's hardcoded constant). **FILL-IN:** bounds are `0..=1_000` (at `r = 1`, `y` is at most the max `rate_cap_bps` of 10,000,000).
* Short base rate = `min(short_cap, max(short_apr, y_short))`. Long base rate = `min(long_cap, max(long_apr, y_long))`.
* `y` reads nothing else: no emission, no emission-set check, no `SubnetAlphaOut` and no validator share.
* `y_bps` is rounded to the nearest bps. At the default multiplier of 2 it is at most 20,000.
* Examples at `X = 2`: `r = 12.83%` gives `y = 25.66%` and `base = 25.66%`. `r = 96%` gives `y = 192%` and `base = 192%`. The launch long cap instead leaves its base at 18%.
* The code computes `y` in `lending_yield_bps_of` of pallet-subtensor with the side's multiplier. **FILL-IN:** this is a current-storage approximation, not a trailing-window dividends or emission measurement; there is no averaging window.

Why: the base can follow the same staking-yield approximation on both sides. The APR is a floor and the cap an upper bound; with no margin and a cap that can hold the rate below the yield, this rule does not guarantee that borrowing costs more than staking earns.

**Short rate (utilisation of the open-interest cap).** Decided by Jacob on 2026-12-15 for release 508. Let `base` be the floor above. Let `u_cap` be how much of the subnet's short open-interest cap is used by open shorts, from 0 to 1: the same counted amount and the same share / pool the open's cap check uses (`ShortCapPrincipalTotal + ShortLiftTotal + ShortClosedCountedThisBlock` over `max_short_share_bps` of the pool TAO), so `u_cap = 1` exactly when no more shorts can open. The short interest rate every open short of that subnet accrues at (before per-position stretch) is:

`r = base + (cap − base) × u_cap`, clamped to `cap`

Linear from the floor at empty books to `rate_cap_bps` (200% at launch) at a full cap. No kink. No new parameters or storage. Longs are unchanged: they keep `min(max(apr, y_long), long_cap)`.

**Per-position stretch.** On top of `r`, a short whose mark exceeds its holdings still stretches as today (update 47 / update 48):

`rate = min(cap, r × max(1, u_stretch))` with `u_stretch = q × ShortSlowPrice / (C + P)`

**Accrual and charge.**

* Interest accrues per block on the opening TAO value `P`, at that block's util-scaled short rate `r` (and the per-position stretch). The debt index is per subnet and re-reads `u_cap` every block, so every open short of the subnet pays the higher rate when utilisation rises, not only new positions. Live spot does not enter the amount.
* A move of the live spot does not change the interest of a short. A pump or a crush after open leaves the charge the same.
* It is **charged** from `C` once in every window of `charge_interval_blocks`, default **1,800 (4 times a day)**, at a random block of the window (update 34).
* **The windows.** The chain's blocks are cut into windows of `charge_interval_blocks`, the same for every position: window `n` is the blocks `n × interval` to `(n + 1) × interval − 1`. A short is charged once in each window after the one it was opened in. After a charge, its next charge is in the next window. There is no grid of each position any more.
* **The block of a charge is random and is decided at that block.** At each block of the window, a short that has not been charged in the window is charged with probability one over the blocks the window has left, this block included. So it is charged exactly once in the window, every block of the window is equally likely, and it has been charged by the last block. The coin of a block reads the hash of the parent block, mixed with the id of the position and the window. Nothing about the block is stored, and nothing on chain can compute it before that block. Section "The schedule" below has the rule in full.
* **The amount is everything owed since the charge before**, whatever the number of blocks between the two. Two charges of a short are between 1 and `2 × interval − 1` blocks apart, and `interval` blocks apart on average.
* The charges of a block run in `on_initialize`. There is no per-block budget (update 35): every short the draw picks in a block is charged in that block, however many others are picked with it.
* A charge that runs after the window it was due in (the hook did not run, or the interval changed) is one charge, for all the blocks since the charge before. The next one is in the window after the block it ran in.
* A close and an end by the chain also settle accrued interest. A deregistration settlement charges no interest (section 10).

**What a check-up does** (updates 20 and 34). A charge is the check-up of a position. It runs once in every charge window, at a random block:

* a short that has not reached its end pays its normal interest;
* a short that the charge leaves with `C = 0` and interest still due defaults (section 8).

**The schedule** (update 34, decided by Jacob on 2026-12-05). One rule decides when the chain charges a position and when it ends one: **once in a window, at a random block, decided at that block.**

* **Why.** A block that everyone knows ahead of time can be traded against. With a known end block, a holder of alpha can pump the price in the block before the chain's close, and the chain's buy-back pays the pumped price. With a known charge block, a default can be timed. Now no one knows the block.
* **The coin.** Think of a circle of 2^64 places. A position stands on one place for one window: its *ticket*, a hash of the window, the position's id (its side, its subnet and its holder), and the previous block's hash at the moment the entry is scheduled (update 43). A block points at one place: its *draw*, the first eight bytes of the hash of its parent block. The position fires at the block if its ticket is on the arc that starts at the draw and covers one part in `blocks left` of the circle. At the last block of the window the arc is the whole circle.
* **Why tickets** (FILL-IN 26). A coin for every open position in every block is one storage read per position per block. The chain keeps the positions of a window in the order of their tickets. The positions that fire at a block are those on one arc, so the hook reads them with one walk and reads no position that does not fire. The work of a block does not grow with the number of open positions.
* **What Jacob accepted with this rule.**
  * The author of the previous block sees its hash first and could grind it. That is not an issue.
  * A holder cannot know the exact block of its end, or of a charge.
  * Random firing can put several charges in one block. It evens out statistically and is better overall.
* **What the rule does not hide** (FILL-IN 30, update 35). A window that has ended with positions left in it is taken whole in the next block, the oldest window first: the block of those positions can be computed. That happens only when root cuts a duration or when the hook did not run. Since update 35 it no longer happens because a block was full: there is no per-block budget, so no position is pushed past its window by others.

**How accrual is computed.** No short is visited per block.

* Each subnet with open shorts has a **debt index** (`DebtIndexes[netuid]`): three running sums. Every block, `on_initialize` reads the subnet's util-scaled short rate `r` once (not the live spot), and adds one term to each sum at a unit price of one:
  * `base`;
  * `base` (stretched branch);
  * `cap`.
* A position stores the three sums of its last accrual. At a charge or a close, `Δ` is the growth of a sum since then, and the interest for those blocks is:

  `P × min(Δ(cap), max(Δ(base), P / (C + P) × Δ(stretched))) / (10,000 × 2,628,000)`

  (with the same 64.64 unit-price scaling the sums keep for the shared accrual denominator).
* `C` and `P` do not change between two accruals, except for the rare dust write-down of custody (FILL-IN below). The three terms are the three branches of the rate rule, summed over the blocks: the base rate, `base × u`, and the cap.
* The result is the exact per-block sum when the position is in one branch for every block between two accruals. The usual case is `u ≤ 1` in every block: the rate is the base rate, and the interest is the base rate on the opening TAO value `P`.
* When the blocks between two accruals are in different branches, the opening TAO and the base rate of each block still count in full. The `max(1, u)` step and the cap are then applied to the blocks as a whole, not block by block. The result is never below the base-rate interest and never above the cap interest of those blocks.
* The work per block is one step per subnet with open shorts. It does not grow with the number of positions. A charge or a close costs the same after one block as after a thousand.
* A subnet gets its index with its first short and loses it with its last. A short accrues from the block after its open to the block in which it ends.

**Interest is burned as TAO** (update 37, decided by Jacob on 2026-12-07; it replaces update 16).

* The interest is taken from `C`, the short's collateral in its custody account, and from nothing else.
* It is **burned**: the TAO leaves total issuance. No account and no pool is credited.
* **The pool is not touched.** No TAO goes into it, no alpha leaves it, and no trade is made. A charge does not move the price, and it does not depend on the pool: it cannot fail.
* No alpha is burned. Alpha issuance does not change at a charge.
* `q` is **not** reduced. The short still owes all of `q`, and `SyntheticOutstanding` does not change.

Event: `InterestCharged { who, netuid, tao, rate_bps }`. `tao` is the interest that left `C` and was burned. `rate_bps` is the rate of the short at the block of the charge. The field `alpha_burned` is removed (`SPEC-longs.md`, FILL-IN 46).

**A flat rate.** With `apr_bps = rate_cap_bps` every position pays that one rate: the base rate is `min(max(apr, y), cap)` and the rate is `min(cap, base × max(1, u))`, so the cap holds both at the APR, whatever the staker yield and whatever the utilisation. `apr_bps = rate_cap_bps = 1,800` is a flat 18% a year, for shorts and for longs. A test checks it.

**Parameter changes apply at once** (update 25). Every sudo change of a parameter applies in the block of the call, also a change that raises a rate. There is no delay, no pending change and nothing to cancel. A new side's `apr_bps` or `rate_cap_bps` counts from the next block's step of the debt index; changing the stored compatibility margin has no rate effect. Changes in `y` or `u` are not parameter changes and apply from the next block.

## 8. Default

A short defaults in two places: a scheduled charge that leaves `C = 0` with interest still due, and an end-block force settle when the chain cannot close the short in full (section 9; Jacob, 2026-12-15). A move of the price alone never defaults a short. Then:

1. `P + C` (the remaining proceeds and collateral after interest) buys alpha back from the pool, up to `q`. The buy is a trade of the chain: it pays no swap fee (update 19).
   * A **minted** short burns the bought alpha. Alpha issuance and `SyntheticOutstanding` fall by the alpha bought, `b`.
   * A **lift-funded** short returns the bought alpha to the pool's reserve and puts its lifted TAO `L` into the pool; it has no residual.
   * If the funds can buy all of `q`, the chain buys exactly `q`. **The leftover TAO goes into the subnet's pool** (it is credited to `SubnetTAO`), with no alpha out. It is not refunded to the holder (update 28).
   * If the funds cannot buy all of `q`, they buy as much as they can, in one buy. TAO that this buy did not spend also goes into the pool.
   * **If the buy fails, all remaining custody TAO is sent into the subnet's pool** (`SubnetTAO`) in the same block, with no alpha out. Nothing is bought (update 17).
   * **A default refunds nothing to the holder**, in every case. All of what custody holds ends in the pool: spent on the buy-back or put in with no alpha out.
2. For a minted short, after the buy and after unspent TAO is in the pool, the remainder `r = q − b` is burned from the subnet's alpha reserve (`SubnetAlphaIn`) with no TAO out, matching a full buy-back's end state for that alpha (update 53). The burn never drops the reserve below the swap minimum that keeps the pool quoting. Only the unburnable part of `r` moves to `ResidualAlpha` and stays counted in issuance. A lift-funded short writes no residual and burns nothing from the reserve.
3. The unpaid interest is forgiven.
4. The position, its schedule and its expiry entry are removed, and `ShortProceedsTotal` falls by `P`.

This rule is for the default only. A close by the holder (section 6) and the chain's full close at an end that fills (section 9) still refund what is left of `P + C` to the holder. A holder whose short is in profit should close it before its end window if it wants a refund.

Event: `ShortDefaulted { who, netuid, alpha_bought, tao_spent, tao_to_pool, residual_alpha, residual_burned }`. `tao_to_pool` is the TAO that went into the pool with no alpha out. `residual_burned` is the residual taken from `SubnetAlphaIn`; `residual_alpha` is only the unburnable remainder. Defaults and these trades can be front-run. That is accepted: MEV shield covers it and defaults are rare.

## 9. Maximum duration and the end by the chain

The maximum duration of a short is `max_short_duration_blocks`. The default is **50,400 (7 days)**, with bounds 7,200 to 4,294,967,295 (update 36). The largest value is about 1,630 years at 12 seconds a block: the chain then never ends a short by itself (`SPEC-longs.md`, FILL-IN 45). "7 days" and "day 8" below are the default: read them as the duration in force and the day after it.

* **Nothing ends a short before its maximum duration** (update 34). For the first 7 days the holder is in control: it can close with its own price limit (`close_short` with `max_tao_in`).
* **Day 8 is the end window.** From `opened_at + max_short_duration_blocks` the chain ends the short at a random block of the next day of blocks (7,200), decided at that block by the rule of section 7 ("The schedule"). The short is always closed in full or force-settled as a default by the end of day 8. A holder that wants its own price limit closes before day 7 ends. After that it accepts the risk.
* **How the window is cut** (FILL-IN 29). Shorts opened in the same 600 blocks, counted from block zero, share the last block of their window: the last block of day 8 of the first block of those 600. So the window of a short starts exactly at `opened_at + duration`, and is shorter than a day by `opened_at mod 600` blocks: between 6,601 and 7,200 blocks. It never starts before the maximum duration and never ends after day 8.
* The duration is read when the hook runs, as before. Raising it moves the windows of open shorts later. Lowering it moves them earlier: every short whose window has ended is ended in the next block (update 35).
* **When the full close can fill, the chain closes the short exactly like a full close by its holder** (section 6), with no slippage bound: settle interest, buy all of `q` back paying from `P` then `C`, burn it (or return it with `L` for a lift-funded short), refund the rest. One thing differs: the chain's close is a trade of the chain, so its buy-back pays no swap fee (update 19).
* **If the chain cannot close the short in full, it force-settles the short in that same block as a default** (section 8; Jacob, 2026-12-15). There is no overdue state, no rate-cap accrual after a failed end, and no retry at later charges:
  * the interest up to that block is charged at the short's own rate;
  * the remaining `P + C` buys back as much of `q` as it can;
  * a minted short burns what it bought and burns what it can of the rest of `q` from `SubnetAlphaIn` (reserve floor: the swap minimum), writing only the unburnable remainder to `ResidualAlpha`; a lift-funded short returns the bought alpha and `L` to the pool and writes no residual;
  * the position is removed; the holder gets nothing;
  * there is no further interest and no later retry.
* The usual reason for a close that fails is a short under water: `P + C` cannot pay for all of `q`. A close that fails for any other reason is handled the same way, for example on a pool that cannot sell `q` at any price.
* **The chain's end that fills puts back no more TAO than the open took** (update 39). When the chain closes a short in full at its end, the pool's TAO gain from that close is burned: `burned = min(max(0, cost − P), SubnetTAO)`, with `cost` the TAO the buy-back paid and `P` the stored proceeds. A lift-funded short puts back `L` and `cost − burned`; a minted short `cost − burned`. The burn is taken out of the pool's TAO reserve with no alpha out, and burned from the subnet account. The holder's cost, refund and interest are those of the close without the rule. A close by the holder (section 6), a default / force settle (section 8) and the deregistration settlement (section 10) are not capped.
* The ends of a block run in `on_initialize` as **one queue across shorts and longs** (update 21, as it stands with update 34): the positions whose end fires at the block, the oldest set of 600 opening blocks first, and of one set the shorts first. Neither side goes first.
  * Each side has its own duration. A position whose window has not started never holds up a position of the other side.
* There is no per-block budget (update 35). Every position whose end fires at the block is ended in that block, and so is every position left in a window that has ended. A sudo cut that ends the windows of thousands of shorts ends them all in the next block; nothing bounds the weight of that block in advance (`SPEC-longs.md`, FILL-IN 37). A full close and a force settle are each one end.
* Shorts on a subnet being dissolved are skipped. The dissolution settles them.

Events:

* `ShortExpired { who, netuid, alpha_bought, tao_spent, refund }`: the chain closed the short in full in its end window. `alpha_bought` is all of `q`.
* `ShortDefaulted { ... }`: the chain could not close the short in full and force-settled it as a default in the same block (section 8).
* `ShortSqueezeBurned { who, netuid, tao }`: the chain's full close burned `tao`, the pool's gain over `P` (update 39). It comes before `ShortExpired` and only when `tao` is above zero. A force settle does not emit this.

**No one can time a trade against the end** (update 34). Before, the end was at one known block: a pump in the block before made the chain's close pay the pumped price, or put the short under water. Now the block is one of about 7,200 and is decided by the hash of the block before it. A pump must last the whole day to be sure to meet the close.

Holders that want a price limit close their own short before day 7 ends, with `max_tao_in`. A short that is left to the chain is closed or force-settled at the pool price of a block no one chose.

## 10. Deregistration settlement

When a subnet is dissolved, every open position on it is settled **in one call, in one block** (updates 9 and 11 of section 17). The call settles every short and every long (`SPEC-longs.md` section 10) and drops the subnet's lending records. There is no batch, no cursor, no record of progress and no share that waits for a later block.

The call walks no staker and pays no staker. **What the positions owe goes into the subnet's pot** (`SubnetTAO`). The cleanup's own staker walk is mainnet's and is not changed. It then pays the pot as it does today.

The cleanup calls lending once, when it has counted the subnet's alpha and before it pays any of the pot.

For the shorts:

* `p̄` is `ShortSettlePrice`, a slow average of the unclamped spot price. `Ā` is `ShortSettleAlpha`, a slow average of `SubnetAlphaIn`. Neither average uses the aggregate owed alpha `S = SyntheticOutstanding`: each position pays as though buying back only its own `q_i`.
* While shorts are open, lending's `on_initialize` advances both averages once per block using the same factor as `SubnetMovingPrice`: `a = SubnetMovingAlpha × b / (b + EMAPriceHalvingBlocks)`, where `b` is the number of blocks since `FirstEmissionBlockNumber − 1`. The new price is `a × spot + (1 − a) × old`; the new reserve is `floor(a × SubnetAlphaIn + (1 − a) × old)`. With no first-emission block, both hold.
* A new price average is seeded at the subnet's live pool spot price, and its reserve at current `SubnetAlphaIn`; both advance from the following block. They are frozen while the subnet is `PendingDissolution` or `Dissolving`. The entries are removed when the last short closes or the subnet's lending records are dropped. If settlement has no entries, it uses the live pool spot and current reserve. The seed and the fallback are unclamped, so a pool above one TAO per alpha settles above one (update 41).
* Both frozen averages are read once in the settlement call. They are not the instantaneous price or reserve.
* Each short owes `floor(q_i × p̄ × Ā / (Ā − q_i))`. The implementation first computes `floor(q_i × p̄)` and then floors the reserve-ratio multiplication (**FILL-IN rounding choice**). If `q_i >= Ā`, computed debt is unbounded (`u64::MAX`).
  * `min(owed_i, custody)` is paid onto the subnet account and into the pot. Custody limits the actual transfer.
  * The rest of custody (`C + P`, minus what was paid) goes to the holder. Splitting shorts across wallets lowers their aggregate buy-back payment compared with one position of the same total `q`; the accepted cost is borne by stakers through the removal pot. Shorts remain in the existing removal ranking with no ranking correction.
* There is no floor and no burned excess.
* The short's `q` leaves `SyntheticOutstanding` and `ShortProceedsTotal` falls by `P`. Dissolution does **not** burn minted residual from `SubnetAlphaIn` (update 53 applies to defaults and end-block force settles on a live subnet): burning mid-settlement would move the reserve before the pot is split, and the cleanup already retires the pool.
* **The settlement charges no interest** (update 22). The interest that accrued since a short's last charge is simply not paid. From the dissolution flag to the settlement, the scheduled charges and expiries of the subnet do not run, and `close_short` is refused with `DissolutionInProgress`.
* **Settlement is infallible.** Every transfer uses balance operations that cannot fail: saturating math, existence not required, no keep-alive or existential-deposit failure path, and the amount moved is the amount read.
  * There is no retry queue and no forced-settlement call.
  * Tests cover edge balances: custody 0, custody below the existential deposit, custody exactly equal to what is owed, owed above custody, a holder account that does not exist, and a fresh pot account.

**The pot after the call.** The cleanup splits the pot, with the shorts' payments in it, by its existing rules:

* Every staker gets its share by its alpha over all the alpha the cleanup counts.
* The alpha that is no stake takes its usual share: the protocol's alpha, and on a newer subnet the pool's own alpha. Mainnet's cleanup recycles that share. So the stakers get a part of what the shorts paid, by their part of the counted alpha, and not all of it.
* For a legacy subnet, mainnet's cleanup refunds the owner's lock by a rule that reads the pot: the owner can get what the stakers did not get of the pot, up to what the subnet account holds beyond the pot. A larger pot can raise a refund that was below that, and never above it.

**Weight.** The call is one step. Its weight is measured: a line in the shorts and a line in the longs of the subnet. It does not grow with the stakers. By the measured weights it is about 41 ms for 50 positions. The caps and the minimum size bound the positions of a subnet: at launch settings each side holds at most 1% of the pool TAO, in positions of at least 10 TAO. The largest pool of mainnet (subnet 64, 188,917 TAO on 2026-12-02) can then hold 188 shorts and 188 longs: about 287 ms, 7% of a block. If sudo raises the caps or lowers the minimum size, a full subnet weighs more in proportion: at caps of 20% the same pool can hold about 3,150 positions on each side, about 4.8 s. The cleanup charges all of it to the block that runs the call. A subnet with no position costs a few reads and writes.

Event: `ShortSettledOnDissolution { who, netuid, price, paid, refund }`.

A short's profit from a deregistration it helped cause is `P − min(owed_i, C + P)` minus the interest it paid before the dissolution. That is accepted.

## 11. Issuance and accounting

* Minted alpha is counted in alpha issuance, the halving schedule, `root_proportion` and the 21M cap, exactly like other alpha. Shorted alpha stays counted while the short is open.
* **A short can trigger the halving** (update 33). Alpha minted by an open short counts toward the subnet's total alpha supply. The alpha emission of a subnet halves when that supply crosses a halving line: the first line is 10,500,000 alpha. A mint can therefore move the subnet across the line, and the subnet's alpha emission is halved while the short is open. That is allowed.
  * The supply falls again by the alpha that a close, an expiry or a default buys back and burns, and by residual minted alpha burned from `SubnetAlphaIn` at a chain settlement (update 53). An interest payment burns no alpha (update 37). If that takes the supply back under the line, the emission is no longer halved.
  * Residual alpha left on `ResidualAlpha` is only the part the reserve floor blocked; it stays counted in the supply.
* Alpha is minted only by `open_short`. It is burned by a close, an expiry or a default buy-back (the amount bought), and by a residual burn from `SubnetAlphaIn` on a minted short's default or end-block force settle when the buy cannot take all of `q`. `ResidualAlpha` holds only what that burn could not take.
* TAO is burned as interest: the interest of a short, straight from its collateral (update 37). It is also burned at the chain's end of a short whose buy-back paid more than its proceeds: the excess `cost − P` leaves the pool's TAO reserve and total issuance (section 9, update 39). Defaults and end-block force settles burn the same class of excess: SubnetTAO restored above what the open removed (update 57).
* **Swap fees** (update 19). The trades a holder makes pay the normal swap fee: the sale of `open_short` and the buy-back of `close_short`. The trades the chain makes for lending pay no swap fee: the buy-back of a default (including an end-block force settle), and the chain's full close at an expiry. The interest of a short is no trade (update 37). The deregistration settlement makes no trade.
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
| `max_short_share_bps` | 100 (1% of the pool TAO at the start of the block) | 1 – 4,294,967,295 (no cap; update 36) | `set_short_params` |
| `max_short_duration_blocks` | 50,400 (7 days) | 7,200 – 4,294,967,295 (never; update 36) | `set_short_params` |
| `min_notional` | 10 TAO | 0.1 – 10,000 TAO | `set_lending_params` |
| `apr_bps` (short) | 1,800 (18%) | 1 – 10,000 | `set_lending_params` |
| `yield_margin_bps` (m) | 500 (5 pts), stored but ignored by both sides | 0 – 10,000 | `set_lending_params` |
| `rate_cap_bps` (short) | 20,000 (200%) | `apr_bps` – 10,000,000 (100,000% a year; `SPEC-longs.md`, FILL-IN 20) | `set_lending_params` |
| `charge_interval_blocks` | 1,800 | 1 – 7,200 | `set_lending_params` |
| `ShortYieldPerRootProportion` (`X_short`) | 2 | 0 – 1,000 (**FILL-IN**, Jacob 2026-12-10) | `set_short_yield_per_root_proportion` |
| `LongYieldPerRootProportion` (`X_long`) | 2 | 0 – 1,000 (**FILL-IN**, Jacob 2026-12-10) | `set_long_yield_per_root_proportion` |
There is no per-block work budget (update 35). `max_charges_per_block`, `max_expiries_per_block`, their hard maxima and the call `set_work_budgets` are removed. The block hook runs every charge and every end the draw picks and counts the measured weight of each one it ran (`SPEC-longs.md`, FILL-INs 37 and 40). The per-block step of the debt indexes (section 7) does one fixed step for each subnet that has open positions, so the subnet limit bounds it. The deregistration settlement is one call (section 10).

Changing a default never rewrites a live chain's stored parameters. A fresh initialisation (mainnet's first upgrade) writes these defaults.

**The start-up step runs at every runtime upgrade** (update 30). Missing values are initialized without resetting existing settings; a missing `LongParams` gets the long defaults (18% APR, 200% cap). There is no migration of the long rates (update 40). Storage version 3 marks the lift-funded-short migration (update 38). A later run changes nothing: a setting root has changed, a switch root has turned on, and every position and book stay as they are.

## 13. Extrinsics, events, errors, storage

**Calls** (pallet-lending):

* user calls: `open_short`, `open_short_with_root_stake`, `close_short`;
* root calls: `set_is_shorting_enabled`, `set_short_params`, `set_lending_params`, `set_short_yield_per_root_proportion` (call index 18). Call index 13, which was `set_work_budgets`, is unused (update 35).

Runtime API views: `params`, `market(netuid)` (pool, spot, the book, `ShortProceedsTotal`, cap room, short `y` as `staker_yield_bps`, util-scaled short rate as `base_rate_bps`, long `y` as `long_staker_yield_bps`, long base rate), `position`, `positions_of`, `quote_open_short`, `quote_close_short`.

**Events:**

* switch and parameters: `IsShortingEnabledSet`, `ShortParamsSet`, `LendingParamsSet`, `ShortYieldPerRootProportionSet`;
* positions: `PositionOpened`, `PositionClosed`, `InterestCharged`, `ShortDefaulted`, `ShortExpired`, `ShortSqueezeBurned`, `ShortSettledOnDissolution`, `PositionRekeyed` (coldkey swap).

**Errors:**

* `ShortingDisabled`, `DissolutionInProgress`, `SubnetNotInEmission`, `StableSubnetNotAllowed`;
* `PositionExists`, `TooManyPositions`, `NoPosition`;
* `InvalidAmount`, `AlphaSupplyCap`, `SlippageExceeded`;
* `BelowMinNotional`, `ShortInterestCapExceeded`, `CoverageNotMet`;
* `InsufficientBalance`, `CloseInsolvent`, `InvalidParams`, `Overflow`.

**Storage** (pallet-lending):

* `IsShortingEnabled`;
* `ShortParamsStore`, `LendingParamsStore`;
* `Positions` (holder, netuid) → \{`q`, `P`, `C`, `opened_at`, accrual, `charge_by`, `kind`, `lifted_tao`, `interest_base`\}. `charge_by` is the last block of the window of the next charge;
* `HolderPositions`, `TotalPositions`;
* `SyntheticOutstanding[netuid]`, `ResidualAlpha[netuid]`, `ShortProceedsTotal[netuid]`, `ShortLiftTotal[netuid]`, `ShortClosedCountedThisBlock[netuid]`;
* `ShortSettlePrice[netuid]` and `ShortSettleAlpha[netuid]`, the slow spot-price and alpha-reserve averages used by per-position dissolution settlement (sections 2 and 10);
* `ShortSlowPrice[netuid]`, the slow spot average used only for short cover at open, half-life 25 blocks (section 2; update 42);
* `DebtIndexes[netuid]`, the debt index that interest accrues on (section 7);
* `BlockStartPools[netuid]`, the pool TAO, the pool alpha and the spot price at the start of a block, with that block's number (section 2). It is written every block while a switch is on, and removed at the subnet's dissolution settlement;
* `Schedule`: the charge of every open position, in the window of its next charge, and its end, in the set of its opening block, each at the place of its ticket (section 7, "The schedule").

No storage records a deregistration settlement: it is whole in one call.

pallet-subtensor: no price storage and no settlement storage. The dissolution cleanup calls one lending hook, once, with the alpha it has counted for the subnet (section 10). A coldkey swap calls lending at its two points (section 11); its error is `ColdkeySwapDestinationHasLendingPositions`.

## 14. Invariants

Each of these is checked in try-state and in tests.

1. Σ `q` over a subnet's open shorts = `SyntheticOutstanding[netuid]`.
2. Σ `P` over a subnet's open shorts = `ShortProceedsTotal[netuid]`. Σ `L` = `ShortLiftTotal[netuid]`.
3. Custody TAO of each position = its `C + P`.
4. Every open ends with `C + P ≥ M × max(P, q × spot)` for that position, with spot read at the start of the block of the open.
5. Every open ends with `ShortProceedsTotal + ShortLiftTotal + ShortClosedCountedThisBlock ≤ max_short_share_bps × T / 10,000`, with `T` the pool TAO at the start of the block of the open, less the proceeds of that open. The closed-this-block term is zero at the start of a block.
6. Alpha issuance changes only by `+q` at an open and by `−bought` at a close, expiry or default. An interest payment does not change it. A close and an expiry buy all of `q` or nothing. Residual alpha comes only from a default and is never burned. An interest payment never lowers `q`.
7. Interest charged = TAO that leaves `C` = TAO burned: total issuance falls by it, to the rao. No account and no pool is credited, and the pool's TAO and alpha do not change at a charge. A close is paid from custody only: it takes nothing from the holder's free balance.
8. After a charge, no position has `C = 0` with interest due; such a position has defaulted.
9. `apr ≤ base ≤ rate ≤ cap` at every accrual.
10. No open short is older than `max_short_duration_blocks` plus the end window of one day, in a block where the hook ran and that follows no cut of the duration: such a cut is made good in the next block. There is no backlog of a per-block budget (update 35). No short is ended by the chain before `opened_at + max_short_duration_blocks`. A short the chain cannot close in full at its end is force-settled as a default in that same block (section 9).
11. A dissolution settles each of its shorts exactly once, in the one settlement call of the subnet, at `S_dereg`, with `paid + refund = custody`, and never fails. After the call the subnet has no position, no lending book and no record of the settlement.
12. What the shorts pay goes into the subnet's pot, and the cleanup splits the pot by its own rules, which lending does not change. Every staker gets what it gets with no lending, plus its share of the shorts' payments by its alpha over all the alpha the cleanup counts.
13. Parameters are within bounds. A change applies in the block of its call; there is no pending change.
14. Deregistration ranking is identical to mainnet's.

## 15. Not in v2.3

Removed: mint floors, mint gates, the deposit, the minimum pool size, the per-block mint limit, partial close, increase, top-up of collateral, the rate exponent `k`, the settlement retry queue and forced settlement, the 7-day slow price and every new price average except the dissolution settlement average, any change of the deregistration ranking, the rate tightening delay and pending parameters, a burn of TAO for interest, a pull from the holder's free balance at a close, a price-triggered default, interest at the deregistration settlement, and swap fees on the trades the chain makes for lending.

## 16. Decisions on the writing-time gaps (Jacob, 2026-12-02 UTC)

1. **Default when `P` buys more than `q`:** buy exactly `q`, burn it, refund the leftover TAO to the holder. Replaced on 2026-12-04 by update 28: the leftover TAO goes into the pool.
2. **Expiry slippage:** no slippage bound. Holders who want one close themselves before expiry.
3. **Work budgets:** sudo-settable, each clamped to a benchmarked hard maximum. Replaced on 2026-12-05 by update 35: there is no work budget.
4. **`IsShortingEnabled` at launch:** false. Sudo switches it on.

## 17. Updates (Jacob, 2026-12-02 to 2026-12-09 UTC)

38. **Per-position slow buy-back settlement, independent side rates and open admission (2026-12-08 UTC).** Both sides use the subnet's own alpha staking yield: `base = min(side cap, max(side APR, y))`. Shorts launch at 18% APR and a 200% cap; longs have independent 18% APR and 18% cap settings in `LongParams`. The old `yield_margin_bps` remains stored but is ignored. The storage-version 2 migration that gave a legacy three-field long layout the stored short APR/cap was cut by update 40. Shorts settle at the two slow averages specified in sections 2 and 10. Each short pays as if buying back only its own alpha: `floor(q_i × p̄ × Ā / (Ā − q_i))`, with no slippage from other shorts. The owner accepts that splitting across wallets lowers the aggregate payment, paid by stakers through the removal pot. The removal ranking does not change. The previously unpublished group-average rule at `289bcdf25` requires no production migration. All three open paths refuse stable-mechanism subnets with `StableSubnetNotAllowed`, and their quotes inherit the same admission guard; root remains `SubnetNotInEmission`. All three open paths drop subtoken and registration-allowed requirements. Shorts still require `FirstEmissionBlockNumber`; longs and buying longs may open before start_call because they do not use this settlement seed. Closing, interest, expiry, default and dissolution still work after those flags flip. `get_subnets_to_emit_to` is unchanged and `lending_in_emission_set` remains for the market view. The zero-seed and one-TAO-capped-seed clauses of this update are superseded by update 41: the settlement average seeds from the live pool spot. No migration or storage-version change is needed for this settlement-pricing change; the independent-long-parameter layout needs none either (its migration was cut by update 40), and `spec_version` stays 500.


These updates are applied in the sections above.

1. **No 7-day slow price inside lending.** That average is dropped. Lending uses the pool's spot price before the short's own sale for the minimum size (sections 2 and 3). Short interest no longer uses live spot (update 47). Cover uses `max(start-of-block spot, ShortSlowPrice)` with a 25-block half-life (update 42). The separate `ShortSettlePrice` average is only for deregistration settlement.
2. **Efficient accrual.** Interest is accrued with per-subnet running sums, with no work per position per block (section 7).
3. **Deregistration settlement price.** `S_dereg` is the frozen slow average of the real buy-back cost price. `SubnetMovingPrice` remains the deregistration-ranking price. The settlement average is seeded from the live pool spot (update 41; section 10).
4. **Expiry.** Unchanged: an automatic full close with no slippage bound. Holders should close before expiry with their own limit (section 9). Update 12 changes what happens when the full close cannot be paid.
5. **Cap.** No new rule. The cap is shared by every short on a subnet, and 1% is the size of the experiment at launch (section 5).
6. **Deregistration ranking and emission.** The ranking code and the emission code are unchanged from `main`, with a diff of zero. The emission of a subnet can still change through its alpha supply: see update 33.
7. **No top-ups (2026-12-02 14:14 UTC).** `add_collateral` and its event `CollateralAdded` are removed. Collateral is fixed at open. Interest is still charged from `C` (sections 4, 6 and 7); update 16 changes what the interest does.
8. **Longs (2026-12-02 12:58 UTC).** Longs are added to the same pallet and the same runtime upgrade, behind their own sudo switch `IsLongingEnabled`, which starts off. `SPEC-longs.md` specifies them. Nothing in the rules of a short changes. Shorts and longs share the per-holder position limit, the work budgets (removed by update 35), the interest and expiry indexes, the debt index of a subnet (it also carries the rate sums of the longs) and the deregistration settlement call. Invariant 12 is stated for a subnet with no open longs. The collateral of a long is ordinary alpha in the split of the pot: it gets the share staked alpha gets, and the long's debt is deducted from that share (`SPEC-longs.md` section 10; updates 11 and 13).
9. **One settlement, in one block (2026-12-02).** Lending's part of a dissolution is atomic. One call settles every short and every long, in the block the cleanup reaches it. There is no batch (`settlement_batch_size` and its hard maximum are removed), no share that waits and no progress record. The full measured weight is charged. Mainnet's own cleanup loop is not rewritten (section 10).
10. **Dust interest of a long (2026-12-02).** The fee alpha of an interest sale that cannot be settled for the block author goes into the pool, and the sale stands. Shorts are not affected. Replaced by update 19: an interest sale pays no swap fee, so the rule has no use.
11. **What the positions owe goes into the pot (2026-12-02).** The settlement call walks no staker and pays no staker. What the shorts pay goes into the subnet's pot, and mainnet's existing staker walk pays the pot as it does today; the alpha that is no stake takes its usual share. This replaces the rule that the shorts' payments go to the stakers alone, and the rule that the owner refund equals that of the same subnet with no lending (section 10, invariant 12). The reason is weight: to find the stakers of one subnet the chain reads about 300,000 stake rows on mainnet, which is more than a block.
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
16. **Short interest buys and burns alpha (2026-12-03; replaced by update 37).** Short interest no longer burns TAO. The interest taken from `C` buys alpha from the subnet's pool and that alpha is burned. `q` is not reduced by it. If the buy fails, the interest is treated as paid anyway, with no retry state (section 7). Jacob did not state these parts; each is the simplest choice:
    * When the buy fails, the TAO goes into the pool's reserve with no alpha out. It is not burned and not kept in custody.
    * `InterestCharged` now reports `tao` and `alpha_burned` in place of `burned`.
17. **Default (2026-12-03).** A short defaults only at a scheduled charge that leaves `C = 0` with interest due. `P` buys back as much of `q` as it can, the bought alpha is burned, and the rest of `q` becomes residual. If the buy-back trade fails, the locked TAO is sent into the subnet's pool at once, the alpha that was not bought becomes residual, and nothing is refunded to the holder. The path that refunded custody to the holder on a failed buy is removed (section 8). Jacob did not state these parts; each is the simplest choice:
    * The rule of section 16, point 1 stays: when `P` buys all of `q`, the leftover TAO goes back to the holder. Replaced by update 28.
    * TAO that a buy of less than `q` could not spend goes into the pool too, with no refund.
    * `ShortDefaulted` has a new field, `tao_to_pool`.
18. **The approximation of the interest across rate levels stays as it is (2026-12-03)** (section 7, "How accrual is computed").
19. **The trades the chain makes for lending pay no swap fee (2026-12-03).** Interest, default, expiry and settlement use a fee-free swap. The dust-fee rule of update 10 is removed. The opens and closes of a user pay the normal fee (section 11). Jacob did not state these parts; each is the simplest choice:
    * The interest buy inside a holder's `close_short` is a trade of the chain: no fee. The buy-back of that close pays the fee. (Since update 37 the interest is burned and is no trade.)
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
26. **Staker yield (2026-12-03; split 2026-12-10).** `y = 2 × root_proportion` was a simple approximation of staker yield chosen on 2026-12-03, for shorts and for longs. It replaces the yield measured from the last block's emission. The base rate was then `min(max(apr, y + m), cap)`; update 38 removes the margin from both sides' formulas (section 7). `y_bps` is rounded to the nearest bps: this part Jacob did not state. **Jacob, 2026-12-10 (re-confirmed 2026-12-11 for `release-505`):** split the hardcoded multiplier into two sudo-settable values, `X_short` and `X_long` (defaults still 2), so short and long base rates can follow different multiples of root proportion.
27. **Choices kept as coded (2026-12-04).** Updates 12 to 26 list choices that Jacob had not stated. Jacob reviewed them and decided on 2026-12-04 UTC to keep each of the choices below as it is coded. No code changed with this update.
    * **An interest buy that cannot be spent** (update 16; section 7). When the pool does not take the interest buy, the TAO goes into the pool's reserve with no alpha out. (No longer applies: update 37.)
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
    * **The deregistration settlement** (updates 9 and 11; section 10). It has no hard weight limit. It stays one call, and its measured weight is charged in full.
    * The decisions of the same day on longs are in `SPEC-longs.md`, decision 35.
28. **A default refunds nothing (2026-12-04).** Decided by Jacob on 2026-12-04 UTC. On a default of a short, when `P` buys back all of `q` with TAO to spare, the leftover TAO goes into the pool: it is credited to the subnet's pool TAO (`SubnetTAO`). It is not refunded to the holder. This replaces section 16, point 1 and the first choice listed under update 17 (section 8).
    * It applies to the default path only: a scheduled charge that leaves `C = 0` with interest still due.
    * A close by the holder and the chain's close at an expiry or at a retry are not changed: they still refund the rest of `P + C` to the holder.
    * `ShortDefaulted.tao_to_pool` reports the leftover. The event has no new field.
29. **A short's buy-back pays a safety margin (2026-12-04).** Decided by Jacob. The buy-back no longer searches, and a short fill is no longer forgiven. The chain prices `q` with the pool formula rounded up, then pays `ceil(cost × (1 + 1/1,000,000))` from custody and runs one swap. Alpha above `q` stays in the pool. It is not returned to the holder. The refund is what custody held minus that payment. If the swap still returns less than `q`, the close is refused with `BuyBackUnderfilled` and nothing is kept. If custody cannot pay the margined amount, the close is the existing insolvent close: `CloseInsolvent` for a holder or an expiry, and a default buys what its proceeds can. There is no second path for a short that can pay the formula but not the margin. Fill-in, awaiting Jacob: the fraction is one millionth. The stress test ran 3,004 real swaps, from tiny pools to a pool priced at 50,000 TAO per alpha, at quote weights 1%, 50% and 99%, with and without the swap fee. The worst shortfall without the margin was 0 rao, so one millionth is already more than ten times any miss that search produced. A larger fraction, up to 0.1%, would not remove any further code: the dust allowance and the second deposit of missing alpha are already gone, and a short that cannot pay the margin uses the existing insolvent close. One millionth still rounds a 1 rao cost up to 2 rao. A close whose buy-back costs less than the existential deposit (500 rao) still empties custody in one withdrawal and splits it, so the cost is not left behind to be dusted. Approved by Jacob on 2026-12-04: a long's interest sale that misses still counts as paid, and there is no second sale. The alpha offered goes into the pool. That rule is not the short's margin.
30. **The start-up step has no version gate (2026-12-04).** Decided by Jacob. The start-up step of the pallet ran once, behind a storage-version marker. On the upgrade that adds the pallet to a running chain, the chain stores that version before the upgrade hooks run, so the step read "already set up" and wrote nothing (audit finding M1). The marker and the gate are removed. The step runs at every runtime upgrade (section 12). How a second run is made harmless is `SPEC-longs.md`, FILL-IN 9.
31. **The checks of an open read the start of the block (2026-12-04).** The minimum size, the cover and the open-interest cap of a short read the spot price and the pool TAO as they were at the start of the block, and not the live pool (sections 2 to 5). The attack this stops: buy alpha, open a short on the pumped pool in the same block, and sell the alpha back. A test runs it, and the checks do not move. The parts that were not stated are fill-ins, awaiting Jacob, in `SPEC-longs.md`:
    * FILL-IN 10: the record is made by the block hook, and only while a switch is on. The other way, a record at the first use in a block, comes after a pump of the same block.
    * FILL-IN 11: the cap is on the pool TAO of the start of the block, less the proceeds of the open.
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
36. **Wider bounds of the caps and of the durations (2026-12-07).** Decided by Jacob. The release starts with shorts at a 1% cap and 7 days and longs at a 1% cap, and root then raises the caps and the durations step by step. So root must be able to set values that the old bounds refused. The launch values do not change.
    * `max_short_share_bps`: from 1 to **4,294,967,295** (was 10,000). Above 10,000 bps the shorts may hold more than the TAO the pool has left. The largest value is no cap (section 5; `SPEC-longs.md`, FILL-IN 43).
    * `max_short_duration_blocks` and `max_long_duration_blocks`: from 7,200 to **4,294,967,295** (was 2,628,000, one year). The largest value is never (section 9; FILL-IN 45).
    * `max_long_share_bps`: from 1 to **90,000** (was 10,000). This one keeps a hard bound: a lift does not move the price and the holder keeps the TAO, so with no bound the longs could take all of a pool but one rao. At the bound the pool keeps a tenth (`SPEC-longs.md`, section 5 and FILL-IN 44).
    * What was checked for large values, and what a large value costs, is in `SPEC-longs.md`, decision 42. Jacob chose that the bounds widen; the three numbers above are fill-ins.
    * `spec_version` is not changed by this update: the branch is not released.
37. **The interest of a short is burned as TAO (2026-12-07).** Decided by Jacob. It replaces update 16. The interest is taken from the short's collateral in custody, and from nothing else, and is burned: it leaves total issuance. The pool is untouched: no TAO in, no alpha out, no trade (section 7; invariants 6 and 7).
    * The rule of update 16 for a buy that fails, and its line in update 27, have nothing left to apply to: a burn cannot fail.
    * The interest inside a holder's close, in the chain's close and at a default is burned in the same way. The buy-back of each of them is as before.
    * A test proves it over eight charges: custody falls by exactly the interest, total issuance falls by it, and the pool's TAO, its alpha and its price are unchanged.
    * Jacob did not state these parts (`SPEC-longs.md`, FILL-IN 46): the event `InterestCharged` loses its field `alpha_burned`; the measured weights of a charge and of a close of a short still include the buy that no longer runs, so they are too high, which is the safe side.
38. **Lift-funded shorts are the default kind of short (2026-12-08).** Requested by the owner. Minted shorts stay, as an option only root can choose. The sections above describe minted shorts. A lift-funded short differs from a minted one only as follows.
    * **Open.** The chain lifts `q` alpha and `L = floor(q × T / R)` TAO out of the pool (`T`, `R`: the pool's TAO and alpha before the open), the same primitive and rounding as a long's lift. It then sells the `q` alpha into the pool with the same swap, fee and `min_tao_out` as the minted sale. Custody holds `C + P + L`. `L` belongs to the pool: it is never refunded to the holder and never counts for interest, cover or solvency. If `L` is 0, if `L ≥ T`, or if `q ≥ R`, the open fails with `InvalidAmount`. Event `ShortLifted { who, netuid, lifted_tao, lifted_alpha }`, before `PositionOpened`.
    * **Close and chain close.** The buy-back uses the same pricing, limit and fee rules. The alpha it buys goes back into the pool's alpha reserve instead of being burned. `L` goes back into the pool's TAO reserve. The holder gets the rest. Event `ShortLiftReturned { who, netuid, lifted_tao, alpha_returned }`.
    * **Default.** The proceeds buy back what they can, fee-free, as before. The alpha goes into the reserve, and `L` and every unspent rao go into the pool. No alpha is left residual. The default cannot fail.
    * **Nothing is minted.** A lift-funded short does not change alpha issuance or the subnet's alpha supply, so it cannot move the halving (update 33 applies to minted shorts only). It has no `AlphaSupplyCap` check.
    * **Same as minted.** Cover, the open-interest cap (both on `P`), interest, duration and the per-holder limit are the same. There are no positions on root or on stable subnets. The deregistration ranking and `SubnetMovingPrice` do not change.
    * **Deregistration settlement.** `owed_i = floor(floor(q_i × p̄) × Ā / (Ā − q_i))` as in section 10. A lift-funded short pays `owed_i + L` into the pot, capped at custody, with `L` first. `L` is counted once: `LongLiftTotal` holds the lifts of longs only. On a pool that did not move after the open, the pot gets back the TAO the open took, so the stakers stay whole.
    * **Switch.** Storage `ShortFunding` (`Lift` or `Mint`, default `Lift`). It is set by the root call `set_short_funding(kind)` (call index 17), which emits `ShortFundingSet { kind }`. It applies to new opens only. Each position records its `kind` and its `lifted_tao`.
    * **Migration.** Storage version 3. Every stored short of the old layout becomes `kind: Mint, lifted_tao: 0`, and `ShortFunding` is set to `Lift` where it is not stored. The runtime `spec_version` is 502 (raised from 501 on 2026-12-09 so that lending follows release 501).
    * **FILL-IN (not stated by the owner).**
      * `L` rounds down.
      * Settlement reports `ShortLiftReturned` with `lifted_tao = min(paid, L)` and `alpha_returned = 0`.
      * The weight of `set_short_funding` reuses that of `set_is_shorting_enabled`.
      * The runtime API quote of an open is computed with the current switch, and its fields are unchanged.
39. **The chain's end of a short burns the pool's TAO gain (anti-squeeze; 2026-12-09).** Decided by Jacob on 2026-12-09 15:41 UTC. The proposal: "Cap the TAO that goes back into the pool at what the short took out when it opened, and burn anything above that. Sam still loses the same amount, but nobody on the subnet profits from squeezing him." Jacob's answer: "yes do this. Make that change now and push to the branch".
    * **Scope.** The chain's close of a short at its end (`CloseBy::Chain`): the close in the end window and every retry of an overdue short. A close by the holder, a default and the deregistration settlement are unchanged.
    * **Rule.** The short took `L + P` TAO out of the pool at its open (`P` only, for a minted short). At the chain's close it would put back `L + cost`. The pool keeps `L + min(cost, P)`, and `burned = min(max(0, cost − P), SubnetTAO)` is taken out of the pool's TAO reserve and burned. Event `ShortSqueezeBurned { who, netuid, tao }`, before `ShortExpired`, only when `tao > 0`.
    * **The holder is unchanged.** The cost, the refund and the interest of the close are those of the close without the rule; only where the gain ends up changes.
    * **A flat price burns a little.** A round trip on a constant-product pool costs more than `P` even when the price did not move: the open's sale paid the swap fee and `P` is what reached custody, and the buy-back adds the one-millionth margin and rounds up (update 29). So the chain's end of a short whose price did not move burns about the open's swap fee plus the margin. With no swap fee it burns only the margin and the rounding.
    * The choices Jacob did not state are `SPEC-longs.md`, FILL-INs 47 to 54.
40. **The long-rate migration is cut (2026-12-09).** Decided by Jacob on 2026-12-09 16:40 UTC: "Cut the long-cap migration... Nothing is released, so no real chain has the old setting." The start-up step no longer copies the old shared APR and rate cap (`LendingParams`) into `LongParams`, and no longer reads a stored three-field long layout. A chain that stores no `LongParams` gets the long defaults, 18% APR and a 200% cap; only root changes them, with `set_long_params`. A stored `LongParams` is left alone. The other steps stay: the removal of the old work-budget key, the lift-funded-short position migration and the `ShortFunding` default. The storage version stays 3: the step writes it unconditionally, and version 3 still marks the position migration of update 38, so nothing points at removed code. `spec_version` is 502. The tests of the copy are removed; a test checks that an upgrade with no stored parameters caps longs at 200% (`SPEC-longs.md`, decision 47).
41. **Settlement seeds from the live pool spot (2026-12-10).** Decided by Jacob on 2026-12-10: keep the chain's `SubnetMovingPrice` capped at 1.0 for emissions and pruning, and seed lending's `ShortSettlePrice` from the real pool spot instead. When the average is first created for a subnet, and when settlement has no stored average, lending uses `spot_price` (the swap's current alpha price). The average still steps with the same factor as `SubnetMovingPrice` while shorts are open. `SubnetMovingPrice` itself is unchanged. No new storage and no migration. `spec_version` stays 502.
42. **Slow cover price for short opens (2026-12-10).** Decided by Jacob on 2026-12-10: add lending-owned `ShortSlowPrice` per subnet, half-life 25 blocks (~5 minutes), updated once per block in the lending block-start hook from the live spot: `next = a * spot + (1 - a) * old` with `a = 1 - 2^(-1/25)` ≈ 0.02735. Seed from the live spot at that hook the first time a subnet is recorded; never first-set mid-block after trades. When a short is opened, cover uses `max(start-of-block spot, ShortSlowPrice)` in place of start-of-block spot alone. Minimum size, longs, and already-open shorts are unchanged. Not `ShortSettlePrice` and not `SubnetMovingPrice`. New empty map; no storage-version bump and no data migration (first write is the seed). `spec_version` stays 502. Superseded for the switch gate by update 48.
43. **Previous block hash in the schedule ticket (2026-12-10).** Decided by Jacob on 2026-12-10: "I want the simple solution which is the previous block hash." The ticket is `blake2_256("lending/ticket", lane, window, side, netuid, holder, parent_hash)` where `parent_hash` is the parent of the block in which the entry is scheduled. No per-block limit and no window-start randomness redesign. Because the ticket is fixed at schedule time, remove/contains look up the stored entry by `(lane, window, side, netuid, holder)` instead of recomputing the ticket. `spec_version` stays 502.
44. **Open-interest cap counts lifted TAO plus sale proceeds (2026-12-10).** Decided by Jacob: the 1% short limit counts each short's lifted TAO `L` plus its sale proceeds `P`, across all open shorts plus the new open. It does not cap shorts at 1% of pool alpha. New book `ShortLiftTotal`; minted shorts add zero. The short interest rate is unchanged. `spec_version` stays 502.
45. **Room freed by a closed short is usable only from the next block (2026-12-10).** Decided by Jacob on Igor's fix: a close must not give its room back within the same block. Opens later in that block are checked as if the closed short's counted amount (`L + P`) were still in the book (`ShortClosedCountedThisBlock`). From the next block on, the freed room is available to anyone. Opens made earlier in the same block still count: the cap is not switched to a start-of-block snapshot of the book alone. `spec_version` stays 502.
46. **ShortLiftTotal backfill and release 505 (2026-12-11).** The L+P book of update 44 lands on chains that already have open lift-funded shorts. Storage version 4 rebuilds `ShortLiftTotal` as Σ `L` over open shorts (idempotent). Without that backfill, try-state invariant 2b fails and the open-interest cap under-counts existing lifts. Updates 41–45 ship with this release. The runtime `spec_version` is 505.
47. **Short interest uses opening TAO value `P`, not live spot (2026-12-11).** Decided by Jacob on 2026-12-11. A short that dumps the subnet's price (or sits on a weak subnet near removal) must not pay almost nothing in interest. Interest accrues on the short's **opening TAO value**: the sale proceeds `P` already stored on the position (`Position.proceeds` / `opening_tao()`). It does **not** use `q × live spot`, and it does **not** use lifted TAO `L` (still the pool's; never interest). Utilisation is `u = P / (C + P)`. The debt index steps base/cap rates only; it no longer reads spot. Long interest and buying-long interest are unchanged. Short auto-close / expiry logic is unchanged. No new position field and no storage migration: `P` was already stored. `spec_version` stays 505.
    * **FILL-IN (stated for implementers; not restated by Jacob):**
      * Exact field: `proceeds` (`P`), not `lifted_tao` (`L`), not `floor(q × spot)` at open (that notional is not stored), and not `max(P, q × spot_at_open)`.
      * There is **no partial close** of a short: close is all-or-nothing, so no pro-rata rewrite of `P` mid-life from a partial exit.
      * Custody dust write-down (`follow_custody`) can lower stored `proceeds` after a burn leaves the account below the existential deposit; later interest then follows the written-down `P`. That path is rare.
      * Views still report `notional = floor(q × spot)` for display; that field is not the interest base.
      * Update 32's "short far under water at extreme spot pays the cap" case for **live** spot is superseded for ordinary accrual: live spot no longer stretches a short. Overdue shorts still pay the cap. The math still saturates a stretched sum at extreme rates.
48. **Frozen short interest base and protected cap principal (2026-12-14).** Approved by Jacob (through Codex) after Spiigot's Dec 14 audit finding: a dump in the block of an open made `P` about 100x too small, and since update 47 that `P` was the interest base for the life of the short (and the amount the 1% cap counted). For a **new** short the chain freezes, at the open, `B = max(P, floor(q x ShortSlowPrice))`, where `ShortSlowPrice` is the slow cover price of the start of the opening block (25-block half-life, update 42) by itself, not its max with spot; if it is not yet seeded the start-of-block spot is used. `B` is stored as `Position.interest_base` and is what `opening_tao()` returns.
    * Interest (base rate and the underwater stretch) accrues on `B`. Later price moves never change it. APR formulas, utilisation `u = q x ShortSlowPrice / (C + P)`, cover, minimum size, settlement, refunds, custody and `ShortProceedsTotal` still use the actual proceeds `P`; no TAO moves differently.
    * The 1% short cap counts `B + L` per short: new book `ShortCapPrincipalTotal` (sum of `opening_tao()`), `+B` on open, `-B` on every end with `B + L` added to `ShortClosedCountedThisBlock` for the rest of that block. `market_view.cap_room` reads the same count. Longs are unchanged.
    * There is no rejection rule for a sale far below the slow price (the proposed 20% rule was dropped).
    * Partial repayment: no dispatchable repays part of a short. `Position::repay_alpha` lowers `B` pro rata with `q`, rounded up, and returns the base released for the cap book, for any future path.
    * Storage version 6: a short stored in the earlier layout is rewritten with `interest_base: None` and keeps its old base, the stored `P` (including dust write-downs); `ShortCapPrincipalTotal` is rebuilt from open shorts. Try-state invariant 2c checks the book.
49. **Short cap denominator: min(start-of-block unchanged, live after the op) (2026-12-14).** Approved by the repo owner. Supersedes the approach in PR #3457 (`min(start, live-before) - (P+L)`). The open-interest cap of a short is one check: numerator `B + L` (update 48), denominator the smaller of (a) start-of-block pool TAO, left unchanged, and (b) the actual live `SubnetTAO` after the funding and sale. `P` and `L` leave the live pool once; they are not also subtracted from the start snapshot. A same-block dump cannot loosen the cap past the live-after balance; a same-block inflow cannot raise it past the start snapshot. `market_view.cap_room` for a lift-funded next open solves `total + 2p <= share * (T - 2p)` as a live-after estimate (was `T - p`).
50. **`ShortSlowPrice` updates every block even while lending is paused (2026-12-14).** Auditor Maciej finding 6, approved by the repo owner: step `ShortSlowPrice` once per block for every active trading subnet (non-root, not dissolving), independent of the three lending switches and of open position counts. New opens stay switch-gated; deregistration handling is unchanged. Separate from the continuous dereg settlement averages. No storage-version bump and no data migration: the first always-on hook visit seeds a missing entry from live spot; an existing entry keeps EMA-stepping. `spec_version` stays 505.
51. **Force settle at end; overdue removed (2026-12-15).** Decided by Jacob on 2026-12-15: "Just force settle them at the end block." A short the chain cannot close in full at its end is force-settled in that same block as a default (section 8): interest is charged, `P + C` buys back what it can, a minted short burns the bought alpha and writes the rest to `ResidualAlpha`, a lift-funded short returns the bought alpha and `L` to the pool, and the position is removed. There is no overdue state, no rate-cap accrual after a failed end, no retry at later charges, and no `ShortOverdue` event. A short that can close in full at its end is unchanged (`ShortExpired`, refund, squeeze burn). Storage version 8 drops the `overdue` field. An overdue short still open at upgrade is rewritten in place and force-settled at its next scheduled charge under the charge hook's weight budget (not in the upgrade itself, which would be unbounded AMM work). Longs and dissolution are unchanged. Ships with runtime `spec_version` 508.
52. **Utilisation-scaled short interest (2026-12-15).** Decided by Jacob for release 508. Short interest uses the open-interest utilisation of the short cap: `r = base + (cap − base) × u_cap`, linear from the floor `base = min(max(apr, y_short), cap)` at empty books to `rate_cap_bps` when the cap is full (`u_cap = 1` exactly when no more shorts can open; same count and share as the open check). No kink, no new parameters or storage. The per-subnet debt index re-reads `u_cap` every block, so every open short of the subnet re-prices together; the existing per-position stretch stays on top. Longs are unchanged. `market_view.base_rate_bps` reports this util-scaled short rate. `quote_open_short` has no rate field and is unchanged.
53. **Burn minted residual from `SubnetAlphaIn` (2026-12-16).** Ordered by Jacob for release 508. When a chain settlement of a **minted** short cannot buy all of `q` back (a default, including an end-block force settle), the unbought residual is burned from the subnet's alpha reserve after the buy-what-you-can step and after unspent TAO is in the pool: take alpha out of `SubnetAlphaIn` with no TAO out and recycle issuance so supply matches a full buy-back. Never drop the reserve below the swap minimum (`MinimumReserve`, 1e6 rao in tests and production). Burn what the reserve can take; write only the unburnable remainder to `ResidualAlpha`. `ShortDefaulted` gains `residual_burned`. Dissolution does not apply this burn: it buys nothing and the cleanup retires the pool; burning mid-settlement would move `SubnetAlphaIn` before the pot is split. Lift-funded shorts and a holder's own close (which still refuses a partial fill) are unchanged. No storage renumbering; `spec_version` stays 508.
54. **Short collateral as locked ROOT stake (2026-12-16).** Ordered by Jacob for release 508 (option 1). A short may take collateral `C` as a lock on the caller's existing root stake (`coldkey` = caller, `hotkey` chosen by the caller, amount `C`): the stake stays on that hotkey on root (netuid 0) and keeps earning root dividends with no new yield math. Root stake is 1:1 TAO, so its value counts as `C`. The free-TAO collateral path (`open_short`) is unchanged; a new call `open_short_with_root_stake` takes the same arguments plus the hotkey (call index append-only; `transaction_version` stays 3). Only `C` is locked; dividends that accrue above the lock stay free. Sale proceeds `P` stay in lending custody and earn nothing. While locked, the locked amount cannot be unstaked, moved, transferred, swapped to another hotkey/netuid, recycled, or burned below the lock: every stake-reduction path that already respects miner collateral / conviction locks also subtracts `RootStakeLockedTotal` (per `(coldkey, hotkey)` and coldkey-wide on root). Interest charges and every settlement (holder close, force-settle at end, default, dissolution) draw from the locked stake by unstaking from root inside the pallet, bypassing staking rate limits and minimums, never fail or get stuck, and reduce the lock by what was drawn; on close the remaining lock is released. Cover at open uses the locked amount as `C`. Interest is still burned. Hotkey swap moves the lock with the stake that moves; coldkey swap re-keys position and lock together; `keep_stake` that would split identity from a locked root position is refused (same class as Greg's hotkey-swap / miner-collateral finding). If stake under a lock drops below it through a path that cannot be blocked, the lock and `C` are written down to what remains (collateral exhaustion); never mint TAO. Root weight is unchanged. New storage: `ShortRootCollateral`, `RootStakeLockedTotal` (no renumbering of existing lending maps). `spec_version` stays 508.
55. **Pool liquidity tax (2026-12-16).** Ordered by Jacob for release 508. Each block, every non-root subnet burns the same fraction of `SubnetTAO` and `SubnetAlphaIn` so the pool price is unchanged. The fraction is `f = 1 - (1 - r)^(1/BLOCKS_PER_YEAR)` with `r` the annual rate in bps/10_000 (default **0** = off at upgrade; root-settable via `AdminUtils::sudo_set_pool_liquidity_tax_bps`, e.g. 1_800 = 18%/yr). TAO leaves the subnet account, `TotalIssuance`, and `TotalStake`; alpha leaves alpha issuance. Reserves never fall below the swap minimum floor (1e6 rao). Lending prices and the slow/moving EMAs track the post-tax spot (ratio unchanged); custody and short/long books are untouched by the tax. Root (netuid 0) is not taxed. `spec_version` stays 508. `PoolLiquidityTaxExemption` (rao, default **0**; `AdminUtils::sudo_set_pool_liquidity_tax_exemption`) leaves the first part of every pool untaxed and raises the rate on the TAO above it so the network total stays that of the flat rate: a pool pays the fraction `f × ΣT / Σ(T − E)⁺ × (1 − E / T)`. The rate on the taxed part never exceeds that of 5_000 bps.
56. **Measured short staker yield; no APR floor (2026-12-16).** Ordered by Jacob for release 508, correcting an earlier carry-floor draft. Short base rate is `min(y_measured, cap)` — no `apr` floor. `y_measured` is an EMA of the real alpha-staker return: each subnet epoch, sum nominator alpha after validator take (what holders of staked alpha receive; not miner incentive, not owner cut, not root-alpha) and divide by the peak of `TotalAlphaStaked` over that tempo (resists unstake-before-epoch inflation), annualised by `BLOCKS_PER_YEAR / tempo`, then EMA-smoothed with exact half-life `StakerYieldHalfLifeBlocks` (default 50_400 = 7 days, root-settable): blend weight `a = 1 − 2^(−tempo/H)`. Zero stake → sample 0. **Before any sample is stored** (fresh upgrade or new subnet), readers fall back to today's value `X_short × root_proportion` (`ShortYieldPerRootProportion`, default 2). The **first** EMA update blends the new sample into that seed with the normal EMA weight (does not replace with the raw sample); later updates are normal EMA. Utilisation scaling is unchanged: `r = base + (cap − base) × u_cap`. Longs keep `min(max(apr, X_long × root_proportion), cap)`. Short `apr_bps` remains in storage for compatibility but does not enter the short base. `spec_version` stays 508.
57. **Burn settle excess on defaults and force settles (2026-12-16).** Ordered by Jacob after Karl's finding: on chain-forced endings (collateral-exhausted default, end-block force settle that cannot fully fill, pre-v8 overdue settle, and defaults whose buy-back fully fills), `buy_back` was spending up to `P+C` and `into_pool` was sending all leftover custody TAO into the pool with no burn, so the pool could end above its pre-open TAO by up to `C`. Apply the same rule as a holder's voluntary close on every settle path: burn `max(0, restored − removed)` where `restored` is the SubnetTAO the settle put into the pool (buy-back spend plus leftover via `into_pool`) and `removed` is what the open took out (`P` for Mint, `L+P` for Lift). TAO up to that amount still goes to the pool. `CloseBy::Chain` fills keep burning `cost − P` through the same helper (no double-burn). `spec_version` stays 508.
