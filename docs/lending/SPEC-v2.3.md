---
title: "Synthetic-mint shorts: spec v2.3"
description: "Normative specification of the shorts-only lending pallet: the slow price, cover, the open-interest cap, interest, default, expiry and deregistration settlement."
---

# Synthetic-mint shorts: spec v2.3

Status: design decided by Jacob on 2026-12-01. This spec stands alone. It replaces every earlier lending spec (v2.0 to v2.2) for the rewrite from `main`. It covers shorts only. Longs were removed on 2026-12-01.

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
| `S` | the subnet's slow price (section 2) |
| `T` | live pool TAO of the subnet (`SubnetTAO`) |
| `M` | cover multiple, `cover_bps / 10,000` |

## 2. The slow price S

`SubnetSlowPrice[netuid]` lives in pallet-subtensor. It is a per-block moving average of the subnet's spot price:

`S ← S + (spot − S) / τ`

* `τ` = `SlowPriceTimeConstant`, **50,400 blocks (7 days)**. It is sudo-settable (section 9).
* The step works on the 64.64 fixed-point bits, with the gap divided as an integer and rounded toward zero, so `S` never passes spot.
* It steps every block for every live non-root subnet, whether or not shorting is on.
* **Seeding.** A new subnet starts at spot when it registers. At the upgrade, every live subnet is seeded from its current `SubnetMovingPrice` (decided by Jacob). On young subnets this starts `S` near zero; the cover floor of 4 × `P` still applies there.
* A subnet with no stored value reads spot. The value is removed when the subnet is dissolved.
* **S is used only inside lending**, for:
  * the cover (section 4);
  * the utilisation `u` and the debt value that interest is charged on (section 7);
  * the minimum size (section 3);
  * the deregistration settlement price (section 10).
* **S does not change deregistration ranking.** `get_network_to_prune` stays exactly as on mainnet `main`, with moving-price ranking. The diff to pallet-subtensor's prune logic must be zero. Emission also keeps its own prices.

## 3. Who can open, and how much

`open_short(netuid, q, collateral, min_tao_out)` checks, in this order:

1. `IsShortingEnabled` is true. Otherwise `ShortingDisabled`.
2. The subnet is not being dissolved. Otherwise `DissolutionInProgress`.
3. The subnet is in the emission set, meaning the coinbase emits to it now (`get_subnets_to_emit_to`). Otherwise `SubnetNotInEmission`.
4. The caller has no open short on this subnet. One short per coldkey per subnet; otherwise `PositionExists`. The caller is also within the per-holder position limit; otherwise `TooManyPositions`.
5. `q > 0` and the mint keeps alpha issuance within the 21M cap. Otherwise `InvalidAmount` / `AlphaSupplyCap`.
6. The simulated sale pays at least `min_tao_out`. Otherwise `SlippageExceeded`.
7. **Minimum size:** `q × S ≥ min_notional`, default **10 TAO**. Otherwise `BelowMinNotional`.
8. **Open-interest cap** (section 5). Otherwise `ShortInterestCapExceeded`.
9. **Cover** (section 4). Otherwise `CoverageNotMet`.
10. The caller can pay `C`. Otherwise `InsufficientBalance`.

Then the chain mints `q`, sells it, locks `P` and `C` in custody, records the position and schedules its first interest charge (section 7). Event: `PositionOpened { who, netuid, q, proceeds, collateral }`.

There is no minimum pool size, no per-block mint limit, no deposit, no increase and no age gate. When shorting is switched off, only new opens stop. Close, top-up, interest, default, expiry and deregistration settlement all keep working.

## 4. Cover

Each position must satisfy, at open:

`C + P ≥ M × max(P, q × S)` with `M = 4` (`cover_bps = 40,000`).

* The right side is rounded up, and `q × S` is rounded down before the max.
* The check uses the position's own numbers only. There is no whole-book rule.
* `P` is part of the valuation because `S` lags spot. With `q × S` alone, minting while spot is above `S` would let a re-mint loop gain.
* Cover is checked only at open. Top-ups only add to `C`. Interest charges reduce `C`, and a short whose `C` runs out defaults (section 8).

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

## 6. Top-up and close

* **Top-up** `add_collateral(netuid, amount)` settles accrued interest first, then adds `amount` to `C`. There is no withdrawal of `C` or `P`, ever. Event: `CollateralAdded`.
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

**Rate.** With utilisation `u = q × S / (C + P)`:

`rate = min(cap, base × max(1, u))`

The rate is linear above `u = 1` and has no exponent parameter. The rate rule is final and has no other terms.

**Accrual and charge.**

* Interest accrues per block on the debt value `q × S`, at the rate read from that block's `S`, `C`, `P` and `y`.
* It is **charged** from `C` every `charge_interval_blocks`, default **1,800 (4 times a day)**.
* Each position has its own grid of due blocks: `opened_at + n × charge_interval_blocks`. Charges are therefore spread over blocks and do not all fire on one boundary.
* A per-block due index is drained in `on_initialize` with a bounded per-block budget (`MaxChargesPerBlock`). Anything left over is carried to the next block.
* A charge that runs late rejoins its grid at the next grid block.
* A touch (top-up or close) also settles accrued interest.

**All interest is burned.** It leaves total issuance and no pool or account is credited. Event: `InterestCharged { who, netuid, burned, rate_bps }`.

**Rate tightening delay.** A sudo change that raises `apr_bps`, `yield_margin_bps` or `rate_cap_bps`, or lowers `rate_delay_blocks`, waits `rate_delay_blocks`, default **21,600 (3 days)**. It is stored as `PendingLendingParams` and applies at its block. A loosening applies at once. Changes in `y` or `u` are not parameter changes and apply at the next accrual.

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

## 10. Deregistration settlement

When a subnet is dissolved, every open short on it is settled:

* `S_dereg` is the subnet's `S`, read **once** at the first settlement step and frozen in the settlement record.
* Each short owes `q × S_dereg`.
  * `min(q × S_dereg, custody)` goes to the subnet's stakers' pot. It is paid out by the existing dissolution rules: stakers-only shares, the owner refund equal to that of the same subnet with no lending, and `dissolution_protocol_alpha_value` and the holder payouts unchanged.
  * The rest of custody (`C + P` after interest, minus what was paid) goes to the holder.
* There is no floor and no burned excess.
* The short's `q` leaves `SyntheticOutstanding` and `ShortProceedsTotal` falls by `P`.
* Accrued interest up to the first settlement step is charged and burned first.
* The walk is batched, **64 shorts per step**, with metered weight, and resumes across blocks.
* **Settlement is infallible.** Every transfer uses balance operations that cannot fail: saturating math, existence not required, no keep-alive or existential-deposit failure path, and the amount moved is the amount read.
  * There is no retry queue and no forced-settlement call.
  * Tests cover edge balances: custody 0, custody below the existential deposit, custody exactly equal to what is owed, owed above custody, a holder account that does not exist, and a fresh pot account.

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
| `SlowPriceTimeConstant` (τ) | 50,400 (7 days) | 7,200 – 648,000 | admin-utils `sudo_set_slow_price_time_constant` |
| `max_charges_per_block` | set from benchmarks | 1 – hard max | `set_work_budgets` |
| `max_expiries_per_block` | set from benchmarks | 1 – hard max | `set_work_budgets` |
| `settlement_batch_size` | 64 | 1 – hard max | `set_work_budgets` |

The per-block work budgets are sudo-settable, but each is clamped to a hard maximum (a runtime constant) that the benchmarks show keeps the block within its weight limit.

Changing a default never rewrites a live chain's stored parameters. A fresh initialisation (mainnet's first upgrade) writes these defaults.

## 13. Extrinsics, events, errors, storage

**Calls** (pallet-lending):

* user calls: `open_short`, `add_collateral`, `close_short`;
* root calls: `set_is_shorting_enabled`, `set_short_params`, `set_lending_params`, `set_work_budgets`.

pallet-admin-utils: `sudo_set_slow_price_time_constant`.

Runtime API views: `params`, `market(netuid)` (pool, `S`, the book, `ShortProceedsTotal`, cap room, `y`, base rate), `position`, `positions_of`, `quote_open_short`, `quote_close_short`.

**Events:**

* switch and parameters: `IsShortingEnabledSet`, `ShortParamsSet`, `LendingParamsSet`, `LendingParamsScheduled`;
* positions: `PositionOpened`, `CollateralAdded`, `PositionClosed`, `InterestCharged`, `ShortDefaulted`, `ShortExpired`, `ShortSettledOnDissolution`, `PositionRekeyed` (coldkey swap);
* pallet-subtensor: `SlowPriceTimeConstantSet`.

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
* interest index `Due` / `NextDue`;
* expiry index (ordered by `opened_at`);
* `DissolvingSubnets` and the settlement record \{frozen `S_dereg`, cursor\}.

pallet-subtensor: `SubnetSlowPrice`, `SlowPriceTimeConstant`.

## 14. Invariants

Each of these is checked in try-state and in tests.

1. Σ `q` over a subnet's open shorts = `SyntheticOutstanding[netuid]`.
2. Σ `P` over a subnet's open shorts = `ShortProceedsTotal[netuid]`.
3. Custody TAO of each position = its `C + P`.
4. Every open ends with `C + P ≥ M × max(P, q × S)` for that position.
5. Every open ends with `ShortProceedsTotal ≤ max_short_share_bps × T / 10,000`, measured right after the open.
6. Alpha issuance changes only by `+q` at an open and by `−bought` at a close, expiry or default. Residual alpha is never burned.
7. Interest charged = TAO burned. No interest reaches `SubnetTAO` or any account.
8. After a scheduled charge, no position has `C = 0` with interest due; such a position has defaulted.
9. `apr ≤ base ≤ rate ≤ cap` at every accrual.
10. No open short is older than `max_short_duration_blocks` plus the expiry backlog. The backlog is bounded by the per-block budget.
11. A dissolution settles each of its shorts exactly once, at the frozen `S_dereg`, with `paid + refund = custody`, and never fails.
12. The owner refund and every holder payout of a dissolved subnet equal those of the same subnet with no lending. Stakers also receive the shorts' payments.
13. Parameters are within bounds, live and pending. A tightening is never applied before its block.
14. Deregistration ranking is identical to mainnet's.

## 15. Not in v2.3

Removed: longs, mint floors, mint gates, the deposit, the minimum pool size, the per-block mint limit, partial close, increase, the rate exponent `k`, the settlement retry queue and forced settlement, and ranking by `S`.

## 16. Decisions on the writing-time gaps (Jacob, 2026-12-02 UTC)

1. **Seeding `S` at the upgrade:** from `SubnetMovingPrice`.
2. **Default when `P` buys more than `q`:** buy exactly `q`, burn it, refund the leftover TAO to the holder.
3. **Expiry slippage:** no slippage bound. Holders who want one close themselves before expiry.
4. **Work budgets:** sudo-settable, each clamped to a benchmarked hard maximum.
5. **`IsShortingEnabled` at launch:** false. Sudo switches it on.
