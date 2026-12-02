---
title: "Synthetic-mint shorts: spec v2.3"
description: "Normative specification of the shorts-only lending pallet: prices, cover, the open-interest cap, interest, default, expiry and deregistration settlement."
---

# Synthetic-mint shorts: spec v2.3

Status: design decided by Jacob on 2026-12-01, with the updates of 2026-12-02 UTC (section 17) applied in the text. This spec stands alone. It replaces every earlier lending spec (v2.0 to v2.2) for the rewrite from `main`. It covers shorts only. Longs were removed from this spec on 2026-12-01; they are specified in `SPEC-longs.md` (2026-12-02 UTC) and ship in the same runtime upgrade behind their own sudo switch.

All times are in blocks (12 s each, 7,200 a day). All amounts are in rao (1 TAO = 10^9 rao). "Sudo" means a root-origin call.

## 1. What a short is

A short lets an account bet that a subnet's alpha price will fall.

* At open the chain **mints** `q` new alpha and **sells it into the subnet's pool** with the normal swap (fees included). The sale's TAO, the proceeds `P`, is locked in a custody account for the position.
* The holder also locks collateral `C`, in TAO, in the same custody account.
* The short owes `q` alpha. It pays interest on the value of that debt.
* The short ends in one of four ways, and each one retires the debt:
  * **close**: the holder buys `q` back;
  * **expiry**: the chain closes it after the maximum duration;
  * **default**: the collateral is gone;
  * **deregistration**: the subnet is dissolved.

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

* **Spot** is the current price of the subnet's pool, as the swap reports it. Inside lending, spot is the price for:
  * the minimum size (section 3), read before the short's own sale;
  * the cover (section 4), read before the short's own sale;
  * the utilisation `u` and the debt value that interest is charged on (section 7), read once per block.
* **`SubnetMovingPrice`** is the price for the deregistration settlement (section 10). It is the price that `get_network_to_prune` ranks on. Lending reads it and never writes it.
* **Deregistration ranking and emission do not change.** `get_network_to_prune` and the emission code stay exactly as on mainnet `main`. The diff to them must be zero.

## 3. Who can open, and how much

`open_short(netuid, q, collateral, min_tao_out)` checks, in this order:

1. `IsShortingEnabled` is true. Otherwise `ShortingDisabled`.
2. The subnet is not being dissolved. Otherwise `DissolutionInProgress`.
3. The subnet is in the emission set, meaning the coinbase emits to it now (`get_subnets_to_emit_to`). Otherwise `SubnetNotInEmission`.
4. The caller has no open short on this subnet. One short per coldkey per subnet; otherwise `PositionExists`. The caller is also within the per-holder position limit (shared with longs); otherwise `TooManyPositions`.
5. `q > 0` and the mint keeps alpha issuance within the 21M cap. Otherwise `InvalidAmount` / `AlphaSupplyCap`.
6. The simulated sale pays at least `min_tao_out`. Otherwise `SlippageExceeded`.
7. **Minimum size:** `q × spot ≥ min_notional`, default **10 TAO**, with spot read before the short's own sale. Otherwise `BelowMinNotional`.
8. **Open-interest cap** (section 5). Otherwise `ShortInterestCapExceeded`.
9. **Cover** (section 4). Otherwise `CoverageNotMet`.
10. The caller can pay `C`. Otherwise `InsufficientBalance`.

Then the chain mints `q`, sells it, locks `P` and `C` in custody, records the position and schedules its first interest charge (section 7). Event: `PositionOpened { who, netuid, q, proceeds, collateral }`.

There is no minimum pool size, no per-block mint limit, no deposit, no increase and no age gate. When shorting is switched off, only new opens stop. Close, interest, default, expiry and deregistration settlement all keep working.

## 4. Cover

Each position must satisfy, at open:

`C + P ≥ M × max(P, q × spot)` with `M = 4` (`cover_bps = 40,000`).

* Spot is read **before** the short's own sale. The sale lowers the price. The short is held to the price that it found, not to the price that it left.
* The right side is rounded up, and `q × spot` is rounded down before the max.
* The check uses the position's own numbers only. There is no whole-book rule.
* On a pool, the sale pays less than `q × spot` (slippage and the fee), so `q × spot` is the larger term. `P` stays in the rule: the cover is never below `M × P`, so the proceeds of a sale can never be the whole cover of the short.
* Cover is checked only at open. `C` is fixed at open: there is no top-up. Interest charges reduce `C`, and a short whose `C` runs out defaults (section 8).

## 5. Open-interest cap

Each subnet keeps a running sum `ShortProceedsTotal[netuid]`, equal to Σ `P` over all its open shorts. A new open is refused if

`ShortProceedsTotal + P_new > max_short_share_bps / 10,000 × T_after`

* `P_new` is this mint's proceeds.
* `T_after` is the **live** pool TAO after this mint's own sale.
* The default for `max_short_share_bps` is **100 (1%)**. It is sudo-settable (section 9).

The sum uses stored proceeds, not current value, so it does not creep as the price moves. It changes by exactly the change in a position's stored `P`:

* `+P` on open;
* `−P` on close, expiry, default and deregistration settlement.

The entry is removed when the subnet's lending record is dropped.

**Math (50/50 constant-product pool, ignoring fees).** Selling the minted alpha into the pool takes `P` out of it, so `T_after = T0 − ΣP` and the cap is `ΣP ≤ s × (T0 − ΣP)`, that is `ΣP ≤ T0 × s / (1 + s)`. Spot scales with `T²`, so:

| `s` | `ΣP` at most | Pool TAO after | Spot after | Spot drop |
|---|---|---|---|---|
| 1% (default) | `T0 / 101` | `0.990 T0` | `0.980 ×` | about 2% |
| 50% | `T0 / 3` | `2/3 T0` | `0.444 ×` | about 56% |

A same-block pump can make the live `T` briefly larger and so enlarge one short slightly. That is accepted.

The cap is shared by every short on a subnet. One short can fill it and keep the others out until it ends. At launch, 1% is the size of the experiment. Sudo raises it later.

## 6. No top-up, and close

* **There is no top-up** (update 7 of section 17). Collateral is fixed at open. A position is opened, and then it is closed in full, expires, defaults or is settled at deregistration. There is no withdrawal of `C` or `P`, ever. `C` only falls, by the interest charged from it.
* **Close** `close_short(netuid, max_tao_in)` closes the **whole** position. There is no partial close. Steps:
  1. Settle accrued interest from `C`. It is burned.
  2. Buy exactly `q` alpha back from the pool with the normal swap (fees included), paying from `P` first and then `C`. Refuse with `SlippageExceeded` if the cost is above `max_tao_in`, and with `CloseInsolvent` if `P + C` cannot pay it.
  3. **Burn** the `q` bought. Alpha issuance and `SyntheticOutstanding` fall by `q`.
  4. Refund what is left of `P + C` to the holder. Remove the position, its interest schedule and its expiry entry, and lower `ShortProceedsTotal` by `P`.
  Event: `PositionClosed { who, netuid, alpha, cost, refund }`.

## 7. Interest

**Base rate.**

`base = min(max(apr, y + m), cap)`

with `apr` = **20%**, `m` = `yield_margin_bps` = **5 percentage points**, `cap` = **200%**.

`y` is the subnet's own recent staker yield, per year, in bps:

`y = ⌊v × 2,628,000 × 10,000 / A⌋`, where `v = ⌊E × V − min(E × R, E × V)⌋`

* `E` = `SubnetAlphaOutEmission[netuid]`, the alpha the last block emitted outside the pool.
* `V` = the validator emission share (`get_float_subnet_validator_emission_cut`).
* `R` = root's share (`get_root_emission_share`).
* `A` = `SubnetAlphaOut[netuid]`, the alpha outside the pool.
* `y = 0` when `A = 0` or the subnet is not in the emission set now. `y` saturates at `u32::MAX`.

Why: borrowing alpha must always cost more than holding it earns.

**Rate.** With utilisation `u = q × spot / (C + P)`:

`rate = min(cap, base × max(1, u))`

The rate is linear above `u = 1` and has no exponent parameter. The rate rule is final and has no other terms.

**Accrual and charge.**

* Interest accrues per block on the debt value `q × spot`, at the rate read from that block's spot, `C`, `P` and `y`. The spot of a block is the pool price at the start of the block, after the chain's own block step.
* A move of the price counts for the blocks that it lasts. A pump of one block changes the interest of a charge interval by 1/1,800 of what the same pump would add over the whole interval.
* It is **charged** from `C` every `charge_interval_blocks`, default **1,800 (4 times a day)**.
* Each position has its own grid of due blocks: `opened_at + n × charge_interval_blocks`. Charges are therefore spread over blocks and do not all fire on one boundary.
* A per-block due index is drained in `on_initialize` with a bounded per-block budget (`MaxChargesPerBlock`). Anything left over is carried to the next block.
* A charge that runs late rejoins its grid at the next grid block.
* A close, an expiry and a deregistration settlement also settle accrued interest.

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

**All interest is burned.** It leaves total issuance and no pool or account is credited. Event: `InterestCharged { who, netuid, burned, rate_bps }`. `rate_bps` is the rate of the short at the block of the charge.

**Rate tightening delay.** A sudo change that raises `apr_bps`, `yield_margin_bps` or `rate_cap_bps`, or lowers `rate_delay_blocks`, waits `rate_delay_blocks`, default **21,600 (3 days)**. It is stored as `PendingLendingParams` and applies at its block. A loosening applies at once. Changes in `y` or `u` are not parameter changes and apply from the next block.

## 8. Default

A short defaults only at a scheduled charge that leaves `C = 0` with interest still due. Then:

1. `P` is used to buy alpha back from the pool with the normal swap (fees included), up to `q`, and the bought alpha is **burned**.
   * Alpha issuance and `SyntheticOutstanding` fall by the alpha bought, `b`.
   * If `P` can buy at least `q`, the chain buys exactly `q` and refunds the leftover TAO to the holder (decided by Jacob: a short in the green gets its proceeds back).
2. The remainder `q − b` moves from `SyntheticOutstanding` to `ResidualAlpha`. It stays counted in issuance and is never burned.
3. The unpaid interest is forgiven.
4. The position, its schedule and its expiry entry are removed, and `ShortProceedsTotal` falls by `P`.

Nothing is credited to `SubnetTAO` directly. The pool gains TAO only through the buy's swap: `P` minus fees, less any refund. Event: `ShortDefaulted { who, netuid, alpha_bought, tao_spent, residual_alpha }`. Defaults and these trades can be front-run. That is accepted: MEV shield covers it and defaults are rare.

## 9. Maximum duration and expiry

A short expires at `opened_at + max_short_duration_blocks`. The default duration is **50,400 (7 days)**, with bounds 7,200 to 2,628,000.

* Expiry uses the **current** parameter value. Raising it extends open shorts, and lowering it makes older shorts overdue at once.
* At expiry the chain closes the short exactly like a full close (section 6), with no slippage bound: settle interest, buy `q` back paying from `P` then `C`, burn it, refund the rest.
* If `P + C` cannot buy all of `q`, it is handled like a default (section 8): buy what `P + C` can, burn it, and move the rest to `ResidualAlpha`.
* Expiries run in `on_initialize`, oldest `opened_at` first, using an index ordered by `opened_at`. Because every short uses the same duration, that order is also the order of expiry.
* There is a bounded per-block budget, and the rest carries over. A sudo cut that makes thousands of shorts overdue is processed over many blocks and never overruns block weight.
* Shorts on a subnet being dissolved are skipped. The dissolution settles them.

Event: `ShortExpired { who, netuid, alpha_bought, tao_spent, refund, residual_alpha }`. People can time trades around a known expiry block. That is accepted.

Holders should close their own short a few blocks before its expiry, with their own slippage limit. A short that is left to expire can be squeezed by a pump in the block before. That is accepted.

## 10. Deregistration settlement

When a subnet is dissolved, every open position on it is settled **in one call, in one block** (updates 9 and 11 of section 17). The call settles every short and every long (`SPEC-longs.md` section 10) and drops the subnet's lending records. There is no batch, no cursor, no record of progress and no share that waits for a later block.

The call walks no staker and pays no staker. **What the positions owe goes into the subnet's pot** (`SubnetTAO`). The cleanup's own staker walk is mainnet's and is not changed. It then pays the pot as it does today.

The cleanup calls lending once, when it has counted the subnet's alpha and before it pays any of the pot.

For the shorts:

* `S_dereg` is the subnet's `SubnetMovingPrice`, the price that `get_network_to_prune` ranks on. It is read **once**, in the settlement call, and every short of the subnet is settled at it. It is not the spot price.
* Each short owes `q × S_dereg`.
  * `min(q × S_dereg, custody)` is paid onto the subnet account and into the pot.
  * The rest of custody (`C + P` after interest, minus what was paid) goes to the holder.
* There is no floor and no burned excess.
* The short's `q` leaves `SyntheticOutstanding` and `ShortProceedsTotal` falls by `P`.
* Accrued interest up to the block of the settlement is charged and burned first. The call takes the subnet's debt index (section 7), so every short pays the same blocks. From the dissolution flag to the settlement, the scheduled charges and expiries of the subnet do not run.
* **Settlement is infallible.** Every transfer uses balance operations that cannot fail: saturating math, existence not required, no keep-alive or existential-deposit failure path, and the amount moved is the amount read.
  * There is no retry queue and no forced-settlement call.
  * Tests cover edge balances: custody 0, custody below the existential deposit, custody exactly equal to what is owed, owed above custody, a holder account that does not exist, and a fresh pot account.

**The pot after the call.** The cleanup splits the pot, with the shorts' payments in it, by its existing rules:

* Every staker gets its share by its alpha over all the alpha the cleanup counts.
* The alpha that is no stake takes its usual share: the protocol's alpha, and on a newer subnet the pool's own alpha. Mainnet's cleanup recycles that share. So the stakers get a part of what the shorts paid, by their part of the counted alpha, and not all of it.
* For a legacy subnet, mainnet's cleanup refunds the owner's lock by a rule that reads the pot: the owner can get what the stakers did not get of the pot, up to what the subnet account holds beyond the pot. A larger pot can raise a refund that was below that, and never above it.

**Weight.** The call is one step. Its weight is measured: a line in the shorts and a line in the longs of the subnet. It does not grow with the stakers. By the measured weights it is about 44 ms for 50 positions. The caps and the minimum size bound the positions of a subnet: at launch settings each side holds at most 1% of the pool TAO, in positions of at least 10 TAO. The largest pool of mainnet (subnet 64, 188,917 TAO on 2026-12-02) can then hold 188 shorts and 188 longs: about 309 ms, 8% of a block. If sudo raises the caps or lowers the minimum size, a full subnet weighs more in proportion: at caps of 20% the same pool can hold about 3,150 positions on each side, about 5.1 s. The cleanup charges all of it to the block that runs the call. A subnet with no position costs a few reads and writes.

Event: `ShortSettledOnDissolution { who, netuid, price, paid, refund }`.

A short's profit from a deregistration it helped cause is `P − q × S_dereg` minus interest. That is accepted.

## 11. Issuance and accounting

* Minted alpha is counted in alpha issuance, the halving schedule, `root_proportion` and the 21M cap, exactly like other alpha. Shorted alpha stays counted while the short is open.
* Alpha is minted only by `open_short`. It is burned only by a close, an expiry or a default buy-back, and only the amount bought. `ResidualAlpha` is never burned.
* Every TAO movement goes through the custody account of its position, which is a sub-account derived from a hash of (side, holder, subnet, opening block).
* Coldkey swap moves a holder's positions to the new coldkey atomically.

## 12. Parameters

All parameters are sudo-settable.

| Parameter | Default | Bounds | Setter |
|---|---|---|---|
| `IsShortingEnabled` | false at launch | bool | `set_is_shorting_enabled` |
| `cover_bps` (M) | 40,000 (4×) | 10,000 – 100,000 | `set_short_params` |
| `max_short_share_bps` | 100 (1% of live pool TAO) | 1 – 10,000 | `set_short_params` |
| `max_short_duration_blocks` | 50,400 (7 days) | 7,200 – 2,628,000 | `set_short_params` |
| `min_notional` | 10 TAO | 0.1 – 10,000 TAO | `set_lending_params` |
| `apr_bps` | 2,000 (20%) | 1 – 10,000 | `set_lending_params` (a raise waits the delay) |
| `yield_margin_bps` (m) | 500 (5 pts) | 0 – 10,000 | `set_lending_params` (a raise waits the delay) |
| `rate_cap_bps` | 20,000 (200%) | `apr_bps` – 1,000,000 | `set_lending_params` (a raise waits the delay) |
| `rate_delay_blocks` | 21,600 (3 days) | 0 – 216,000 | `set_lending_params` (a cut waits the delay) |
| `charge_interval_blocks` | 1,800 | 1 – 7,200 | `set_lending_params` |
| `max_charges_per_block` | set from benchmarks | 1 – hard max | `set_work_budgets` |
| `max_expiries_per_block` | set from benchmarks | 1 – hard max | `set_work_budgets` |

The per-block work budgets are sudo-settable, but each is clamped to a hard maximum (a runtime constant) that the benchmarks show keeps the block within its weight limit.

The runtime sets these values from the benchmarks: `max_charges_per_block` 32 (hard maximum 64), `max_expiries_per_block` 16 (hard maximum 16). Shorts and longs share the budgets, so each hard maximum is set by the side that costs more: an expiry of a long costs more than an expiry of a short. The per-block step of the debt indexes (section 7) is not a budget: it does one fixed step for each subnet that has open positions, so the subnet limit bounds it. The deregistration settlement has no budget: it is one call (section 10).

Changing a default never rewrites a live chain's stored parameters. A fresh initialisation (mainnet's first upgrade) writes these defaults.

## 13. Extrinsics, events, errors, storage

**Calls** (pallet-lending):

* user calls: `open_short`, `close_short`;
* root calls: `set_is_shorting_enabled`, `set_short_params`, `set_lending_params`, `set_work_budgets`.

Runtime API views: `params`, `market(netuid)` (pool, spot, the book, `ShortProceedsTotal`, cap room, `y`, base rate), `position`, `positions_of`, `quote_open_short`, `quote_close_short`.

**Events:**

* switch and parameters: `IsShortingEnabledSet`, `ShortParamsSet`, `LendingParamsSet`, `LendingParamsScheduled`;
* positions: `PositionOpened`, `PositionClosed`, `InterestCharged`, `ShortDefaulted`, `ShortExpired`, `ShortSettledOnDissolution`, `PositionRekeyed` (coldkey swap).

**Errors:**

* `ShortingDisabled`, `DissolutionInProgress`, `SubnetNotInEmission`;
* `PositionExists`, `TooManyPositions`, `NoPosition`;
* `InvalidAmount`, `AlphaSupplyCap`, `SlippageExceeded`;
* `BelowMinNotional`, `ShortInterestCapExceeded`, `CoverageNotMet`;
* `InsufficientBalance`, `CloseInsolvent`, `InvalidParams`, `Overflow`.

**Storage** (pallet-lending):

* `IsShortingEnabled`;
* `ShortParamsStore`, `LendingParamsStore`, `PendingLendingParams`;
* `Positions` (holder, netuid) → \{`q`, `P`, `C`, `opened_at`, accrual, `charge_at`\};
* `HolderPositions`, `TotalPositions`;
* `SyntheticOutstanding[netuid]`, `ResidualAlpha[netuid]`, `ShortProceedsTotal[netuid]`;
* `DebtIndexes[netuid]`, the debt index that interest accrues on (section 7);
* interest index `Due` / `NextDue`;
* expiry index (ordered by `opened_at`).

No storage records a deregistration settlement: it is whole in one call.

pallet-subtensor: no price storage and no settlement storage. The dissolution cleanup calls one lending hook, once, with the alpha it has counted for the subnet (section 10).

## 14. Invariants

Each of these is checked in try-state and in tests.

1. Σ `q` over a subnet's open shorts = `SyntheticOutstanding[netuid]`.
2. Σ `P` over a subnet's open shorts = `ShortProceedsTotal[netuid]`.
3. Custody TAO of each position = its `C + P`.
4. Every open ends with `C + P ≥ M × max(P, q × spot)` for that position, with spot read before its sale.
5. Every open ends with `ShortProceedsTotal ≤ max_short_share_bps × T / 10,000`, measured right after the open.
6. Alpha issuance changes only by `+q` at an open and by `−bought` at a close, expiry or default. Residual alpha is never burned.
7. Interest charged = TAO burned. No interest reaches `SubnetTAO` or any account.
8. After a scheduled charge, no position has `C = 0` with interest due; such a position has defaulted.
9. `apr ≤ base ≤ rate ≤ cap` at every accrual.
10. No open short is older than `max_short_duration_blocks` plus the expiry backlog. The backlog is bounded by the per-block budget.
11. A dissolution settles each of its shorts exactly once, in the one settlement call of the subnet, at `S_dereg`, with `paid + refund = custody`, and never fails. After the call the subnet has no position, no lending book and no record of the settlement.
12. What the shorts pay goes into the subnet's pot, and the cleanup splits the pot by its own rules, which lending does not change. Every staker gets what it gets with no lending, plus its share of the shorts' payments by its alpha over all the alpha the cleanup counts.
13. Parameters are within bounds, live and pending. A tightening is never applied before its block.
14. Deregistration ranking is identical to mainnet's.

## 15. Not in v2.3

Removed: mint floors, mint gates, the deposit, the minimum pool size, the per-block mint limit, partial close, increase, top-up of collateral, the rate exponent `k`, the settlement retry queue and forced settlement, the 7-day slow price and every other new price average, and any change of the deregistration ranking.

## 16. Decisions on the writing-time gaps (Jacob, 2026-12-02 UTC)

1. **Default when `P` buys more than `q`:** buy exactly `q`, burn it, refund the leftover TAO to the holder.
2. **Expiry slippage:** no slippage bound. Holders who want one close themselves before expiry.
3. **Work budgets:** sudo-settable, each clamped to a benchmarked hard maximum.
4. **`IsShortingEnabled` at launch:** false. Sudo switches it on.

## 17. Updates (Jacob, 2026-12-02 UTC)

These updates are applied in the sections above.

1. **No slow price.** The 7-day slow price is dropped. There is no new price average anywhere, and no new price storage in pallet-subtensor. Lending uses the pool's spot price: before the short's own sale for the minimum size and the cover, and block by block for the utilisation and the interest (sections 2, 3, 4 and 7).
2. **Efficient accrual.** Interest is accrued with per-subnet running sums, with no work per position per block (section 7).
3. **Deregistration settlement price.** `S_dereg` is the frozen `SubnetMovingPrice`, the price that the deregistration ranking reads (section 10).
4. **Expiry.** Unchanged: an automatic full close with no slippage bound. Holders should close before expiry with their own limit (section 9).
5. **Cap.** No new rule. The cap is shared by every short on a subnet, and 1% is the size of the experiment at launch (section 5).
6. **Deregistration ranking and emission.** Unchanged from `main`, with a diff of zero.
7. **No top-ups (2026-12-02 14:14 UTC).** `add_collateral` and its event `CollateralAdded` are removed. Collateral is fixed at open. Interest is still charged from `C` and burned (sections 4, 6 and 7).
8. **Longs (2026-12-02 12:58 UTC).** Longs are added to the same pallet and the same runtime upgrade, behind their own sudo switch `IsLongingEnabled`, which starts off. `SPEC-longs.md` specifies them. Nothing in the rules of a short changes. Shorts and longs share the per-holder position limit, the work budgets, the interest and expiry indexes, the debt index of a subnet (it also carries the rate sums of the longs) and the deregistration settlement call. Invariant 12 is stated for a subnet with no open longs. The collateral of a long is ordinary alpha in the split of the pot: it gets the share staked alpha gets, and the long's debt is deducted from that share and stays in the pot (`SPEC-longs.md` section 10; update 11).
9. **One settlement, in one block (2026-12-02).** Lending's part of a dissolution is atomic. One call settles every short and every long, in the block the cleanup reaches it. There is no batch (`settlement_batch_size` and its hard maximum are removed), no share that waits and no progress record. The full measured weight is charged. Mainnet's own cleanup loop is not rewritten (section 10).
10. **Dust interest of a long (2026-12-02).** The fee alpha of an interest sale that cannot be settled for the block author goes into the pool, and the sale stands (`SPEC-longs.md` section 7). Shorts are not affected.
11. **What the positions owe goes into the pot (2026-12-02).** The settlement call walks no staker and pays no staker. What the shorts pay goes into the subnet's pot, and mainnet's existing staker walk pays the pot as it does today; the alpha that is no stake takes its usual share. This replaces the rule that the shorts' payments go to the stakers alone, and the rule that the owner refund equals that of the same subnet with no lending (section 10, invariant 12). The reason is weight: to find the stakers of one subnet the chain reads about 300,000 stake rows on mainnet, which is more than a block.
