# Synthetic-mint shorts: build spec v2.2

Status: build spec, matching the code on `lending-v2-synthetic` at runtime spec_version 500. Approved by Jacob on 2026-12-01. v2.2 replaces `SPEC-v2.1.md` for shorts. Longs are on hold: their rules are section 7 of `SPEC-v2.1.md`, read with the slow price `S` of section 1 below in place of the TWAP median and the SMA30, and they stay disabled.

Amounts are in rao (1 TAO = 1 alpha = 10^9 rao). Prices are TAO per alpha in 64.64 fixed point. "bps" is 1/10,000. A year is 2,628,000 blocks.

## 0. What v2.2 changes

| | v2.1 | v2.2 |
|---|---|---|
| Prices | spot, a 3-day TWAP median, a 30-day rank SMA, a pool-TAO EMA | spot and one slow price `S` per subnet (section 1) |
| Deregistration ranking (P13) | 30-day SMA ring | lowest `S` (section 1) |
| Short cover (P2) | whole book bought back in a pool pumped 3× | each short on its own: `C + P ≥ M × max(P, q × S)`, M = 4 (section 2) |
| Rate floor (P3) | `apr` | `max(apr, y + m)`, `y` the subnet's staker yield (section 3) |
| Interest destination (P4) | the subnet's pool | recycled: it leaves total issuance (section 3) |
| Dereg settlement (P12) | `q × r`, `r = min(T_flag, T_ema, T_A) / all_alpha` | `q × max(S, floor)`: `q × S` to the stakers, the rest recycled (section 5) |
| Dereg zone (P16) | zone-minted alpha settles at its own proceeds | deleted; the floor stored at every mint and the mint gates replace it (sections 4 and 5) |
| Mint gates | emission set | emission set and gates (a) to (d) (section 4) |
| Switch (P1) | `Enabled` / `set_enabled` | `IsShortingEnabled` / `set_is_shorting_enabled` |

Unchanged from v2.1: no forced trades, no term, no withdrawal, one short per coldkey per subnet, the rate curve above its floor, the charge schedule, default at exhausted collateral, the per-block mint limit (P8), the minimum pool depth (P18), the deposit (P19), the 21M alpha cap (P23), the emission price (P14), holder payouts at dissolution (`dissolution_protocol_alpha_value` and the v497 pot split) and conviction (minted and bought-back alpha count as before).

### 0.1 Deleted

| Deleted | Kind | Replaced by |
|---|---|---|
| `LendingParams.twap_samples`, `twap_interval_blocks` | parameters | `S` |
| `ShortParams.stress_bps` | parameter | `cover_bps` |
| `DeregParams.zone_bps`, `pool_tao_ema_blocks`, `rank_window_days` | parameters | the floor and the gates; `S` |
| `TwapRing`, `RankRing`, `RankPrice`, `RankGeneration`, `RankRingGeneration`, `PoolTaoEma` | storage | `SubnetSlowPrice` (pallet-subtensor) |
| `InterestTotals` | storage | nothing: interest is recycled, not credited to a pool |
| `Enabled` | storage | `IsShortingEnabled` (the value carries) |
| `Dissolving.t_flag`, the dereg rate `r`, `SettlementStage::Accruing` | dissolution record | `Settlement.price` (`S` at the deregistration), one visit per short |
| P16 zone settlement and its position fields | rule | `Leg::Short.floor` |
| `PriceRingMissing`, `SettlementRateNotRead` | errors | none |
| `Disabled` | error | `ShortingDisabled` |
| `InterestCharged.to_pool` | event field | `burned` |

## 1. The slow price S

`SubnetSlowPrice[netuid]` (pallet-subtensor) is a per-block exponential average of the subnet's spot price:

`S ← S + (spot − S) / τ`

computed on the 64.64 bits with the gap divided as an integer and rounded toward zero, so `S` never passes spot. τ = `SlowPriceTimeConstant` = **50,400 blocks (7 days)**: after a step in spot, `S` covers 63% of the gap in 7 days and 95% in 21.

* It steps every block for every live non-root subnet, in the block step that updates the other price averages, whether or not shorting is enabled.
* It is seeded at spot when a subnet registers and, at the upgrade, from `SubnetMovingPrice` for every live subnet. It is removed when the subnet is dissolved. A subnet with no stored value reads spot.
* **Ranking (P13):** `get_network_to_prune` takes the non-immune subnet with the lowest `S` (ties broken as before, by earlier registration). A subnet that has not started ranks at zero. There is no ring and no 30-day window. Emission keeps `SubnetMovingPrice`.
* Lending reads `S` for everything that is not the trade itself: the cover, the stretch `u`, the debt value interest is charged on, the minimum notional, the floor, gate (c) and the dereg settlement. There is no other lending price.

## 2. Shorts (normative)

1. **Open** `open_short(netuid, q, C, min_tao_out)` and **increase** `increase_short(netuid, extra_q, extra_C, min_tao_out)`: mint `q` alpha and sell it into the pool; the proceeds `P` and the collateral `C` are held in the position's custody account. An increase accrues the position's interest first. The checks, in order:
   * `IsShortingEnabled` (`ShortingDisabled`); the subnet is not being dissolved (`DissolutionInProgress`); it is in the emission set (`SubnetNotInEmission`);
   * P18 pool depth before and after (`PoolTooShallow`), P23 (`AlphaSupplyCap`), P8 (`OpenImpactTooHigh`), `min_tao_out` (`SlippageExceeded`);
   * the mint gates of section 4;
   * P10 `q × S ≥ min_notional` (`BelowMinNotional`);
   * **cover:** `C + P ≥ ⌈max(P, ⌊q × S⌋) × cover_bps / 10,000⌉` (`CoverageNotMet`), with `q` and `P` the position's totals after the mint. `P` is in the valuation because `S` lags spot: on `q × S` alone a re-mint loop would gain while spot is above `S`.
   * The mint stores the position's **floor** (section 5).
2. **Interest:** section 3.
3. **Close** `close_short(netuid, alpha, max_tao_in)`: accrue, buy `alpha` from the pool and burn it, paying from `P` then `C`. A full close refunds the rest of `C`, `P` and the deposit. A partial close needs the cover rule to hold afterwards **or** the position's `u` not to rise; it keeps the position's floor.
4. **Default:** at a scheduled charge that leaves `C = 0` with interest still due, `P` is credited to the pool's TAO reserve, the deposit is burned, `q` moves from `SyntheticOutstanding` to `ResidualAlpha`, and the unpaid interest is forgiven.
5. **Top-up** `add_collateral(netuid, tao)`: accrue, then add. There is no withdrawal.
6. **Switch off** (`IsShortingEnabled = false`): `open_short` and `increase_short` fail; close, top-up, interest, defaults and dissolution settlement go on.
7. **Dissolution:** section 5.

## 3. Interest and the rate floor

Interest accrues per block on the debt value `N = q × S` and is charged every `charge_interval_blocks` from `C`. Every charge is **recycled** (`recycle_tao`): the TAO leaves total issuance. Nothing is credited to the pool, so there is no interest total to reconcile.

`u = q × S / (C + P)`, and with `base = min(max(apr, y + m), cap)`:

`rate = min(cap, base × max(1, u^k))`

evaluated as in v2.1 (k floored multiplications, stopping at the cap). `apr` = 20%, `k` = 1, `cap` = 200%, `m` = `yield_margin_bps` = **5 percentage points**.

**The staker yield y.** `y` is the subnet's own staker yield for the last block, per year, in bps, read from storage the coinbase already writes (`LendingPoolInterface::staker_yield_bps`):

`y = ⌊v × 2,628,000 × 10,000 / A⌋`, `v = ⌊E × V − min(E × R, E × V)⌋`

* `E` = `SubnetAlphaOutEmission[netuid]`, the alpha the last block emitted to the subnet outside its pool;
* `V` = the validator share of that emission (`get_float_subnet_validator_emission_cut`), `R` = root's share of it (`get_root_emission_share`): `v` is exactly what the coinbase adds to `PendingValidatorEmission` for that block, the alpha that goes to the subnet's alpha stakers;
* `A` = `SubnetAlphaOut[netuid]`, the alpha outside the pool, which is what earns `v`.

Bounds: `y = 0` when `A = 0` or the subnet is not one the coinbase emits to now (`get_subnets_to_emit_to`); `y` saturates at `u32::MAX`; the base is capped at `cap`, so the floor never exceeds the rate cap. `y` adds no storage and no parameter. It is read at each accrual, so the floor follows the emission schedule block by block; one block's `E` is the same every block between changes of the emission split, so there is nothing to average.

Why: with the floor at `apr` alone, on a subnet whose stakers earn more than `apr` a covered short could borrow alpha for less than holding it earns. `y + m` keeps borrowing dearer than staking by the margin.

## 4. Mint gates

`open_short`, `increase_short` and their quotes (`quote_open_short`, `quote_increase_short`) run the gates once, after the pool-depth, limit and slippage checks and before the minimum notional and the cover. "Leaves" means the pool after the mint's own sale, from the same swap simulation the quote uses. No other call is gated: a short can always close and top up.

| Gate | Fails when | Error |
|---|---|---|
| (a) | the subnet is the one `get_network_to_prune` would take now (no candidate: passes) | `SubnetIsPruneCandidate` |
| (b) | the mint leaves spot below the floor this mint stores (section 5) | `SpotBelowFloor` |
| (c) | the mint leaves spot below `(1 − g) × S`, `g` = `spot_gap_bps` = **15%** | `SpotBelowSlowPrice` |
| (d) | on a legacy-rule subnet (`NetworkRegisteredAt ≤ TaoInRefundDeploymentBlock`), the mint leaves more alpha in the pool than outside it | `PoolAlphaExceedsOutside` |

* Gate (d) compares `SubnetAlphaIn + q` with `SubnetAlphaOut`, both read before the mint. All of `q` counts as in the pool: the sale's fee alpha is sold into the pool for the block author by the same call, so `SubnetAlphaIn` rises by exactly `q`. A mint never raises `SubnetAlphaOut`. Subnets registered after the refund deployment are not gated by (d).
* Gates (b) and (c) use the simulated spot after the sale, which is the spot the quote reports (`spot_after`).
* The first failing gate, in the order (a) to (d), is the error.
* The emission-set gate of v2.1 stays. Gates (a) to (d) do not make it redundant: none of them asks whether the subnet receives emission, and a subnet out of the emission set can pass all four.
* The Igor price-run gate (e) is on hold and not built.

## 5. The floor and the dereg settlement

**Floor.** Every mint computes

`floor = (1 − d) × min S over every other live subnet`, `d` = `floor_discount_bps` = **5%**

excluding the subnet itself and root (zero when it is the only live subnet), and the position stores it (`Leg::Short.floor`). The subnet with the lowest `S` is the one deregistration takes, so a subnet is deregistered at about this price or above. On an increase the stored floor becomes the mean of the old floor and the new mint's floor weighted by their `q`, rounded down. A partial close keeps it. Shorts open at the upgrade get floor 0: they settle at `S`.

**Settlement.** When the subnet is dissolved, each short pays, per alpha it owes, `max(S_dereg, floor)`:

* `S_dereg` is the subnet's `S` read once at the first settlement step and frozen in the settlement record (`Settlement.price`); the dissolution flag stopped its per-block update.
* **market part** `min(⌊q × S_dereg⌋, C + P)` goes into the subnet's pot for the **stakers** (`Dissolving.settled_tao`, paid by the stakers-only shares; the owner refund is computed as for the same subnet with no lending);
* **excess** `⌊q × max(S_dereg, floor)⌋ − ⌊q × S_dereg⌋`, capped at what the market part left, is **recycled**;
* the payment is capped at `C + P`, and a short that cannot pay both pays the market part first: the stakers are made whole before anything is recycled;
* the rest of the custody, the deposit included, returns to the holder. `q` leaves `SyntheticOutstanding`; no alpha is minted or burned.
* Before it pays, the short's interest is accrued to the block of the first step and recycled.

The walk is v2.1's: the per-subnet index, at most 64 visits per step and what the weight meter affords, a retry queue (`SettlementRetry`), `ShortSettlementFailed` on every failed visit, and the cleanup held until the queue is empty. Each short is one visit. `force_settle_short(netuid, who, write_off)` (root) settles a queued short in the call; with `write_off`, and only if that fails again, it removes the short and pays what custody holds in the order pot, recycle, holder, each at most what the settlement owed it; the remainder stays in the custody account and is reported.

Holder payouts are unchanged: the recycled excess never enters the pot.

## 6. Parameters

Every parameter is set by root. The lending groups are set whole through `set_lending_params`, `set_short_params`, `set_long_params` and `set_dereg_params`; a value out of bounds fails `InvalidParams`; the new group is live in the next block, except that a tightening of `LendingParams` (an increase of `apr_bps`, `yield_margin_bps` or `rate_cap_bps`, any change of `rate_k`, a decrease of `rate_delay_blocks`) waits the `rate_delay_blocks` in force at the call. `rate_cap_bps ≥ apr_bps` is checked across the live and the pending group.

| Parameter | Storage → field | Setter | Bounds | Launch |
|---|---|---|---|---|
| Shorting on (P1) | `IsShortingEnabled` | `set_is_shorting_enabled` | — | false |
| Longs on (L1) | `LongsEnabled` | `set_longs_enabled` | — | false |
| Slow price time constant τ | `SlowPriceTimeConstant` (pallet-subtensor) | `AdminUtils.sudo_set_slow_price_time_constant` | 7,200 ≤ v ≤ 648,000 | 50,400 (7 days) |
| Base APR (P3) | `LendingParams.apr_bps` | `set_lending_params` | 1 ≤ v ≤ 10,000 | 2,000 |
| **Yield margin m** (new) | `LendingParams.yield_margin_bps` | `set_lending_params` | 0 ≤ v ≤ 10,000 | 500 |
| Curve exponent (P5) | `LendingParams.rate_k` | `set_lending_params` | 1 ≤ v ≤ 8 | 1 |
| Rate cap (P5) | `LendingParams.rate_cap_bps` | `set_lending_params` | `apr_bps` ≤ v ≤ 1,000,000 | 20,000 |
| Rate-tightening delay | `LendingParams.rate_delay_blocks` | `set_lending_params` | 0 ≤ v ≤ 216,000 | 21,600 |
| Charge cadence (P15) | `LendingParams.charge_interval_blocks` | `set_lending_params` | 1 ≤ v ≤ 7,200 | 360 |
| Min pool depth (P18) | `LendingParams.min_pool_tao` | `set_lending_params` | 100 TAO ≤ v ≤ 100,000 TAO | 1,000 TAO |
| Min position (P10) | `LendingParams.min_notional` | `set_lending_params` | 0.1 TAO ≤ v ≤ 10,000 TAO | 10 TAO |
| Deposit (P19) | `LendingParams.deposit` | `set_lending_params` | 0 ≤ v ≤ 10 TAO | 0.1 TAO |
| Cover multiple M (P2) | `ShortParams.cover_bps` | `set_short_params` | 10,000 ≤ v ≤ 100,000 | 40,000 |
| Net mint per block (P8) | `ShortParams.open_limit_bps` | `set_short_params` | 1 ≤ v ≤ 1,000 | 100 |
| **Floor discount d** (new) | `ShortParams.floor_discount_bps` | `set_short_params` | 0 ≤ v ≤ 5,000 | 500 |
| **Spot gap g** (new) | `ShortParams.spot_gap_bps` | `set_short_params` | 1 ≤ v ≤ 10,000 | 1,500 |
| Long stress / floor (L2) | `LongParams.stress_bps`, `stress_floor_bps` | `set_long_params` | as v2.1 | 20,000 / 15,000 |
| Lift cap (L5), gross lift per block (L8) | `LongParams.lift_cap_bps`, `open_limit_bps` | `set_long_params` | as v2.1 | 1,000 / 100 |
| Longs per subnet | `DeregParams.max_long_positions_per_subnet` | `set_dereg_params` | current max count ≤ v ≤ 1,024 | 256 |

**Count:** 19 tunables (`LendingParams` 9, `ShortParams` 4, `LongParams` 4, `DeregParams` 1, τ) and the two switches; v2.1 had 20. v2.2 adds five (τ, `cover_bps`, `yield_margin_bps`, `floor_discount_bps`, `spot_gap_bps`) and deletes six (0.1). Not settable: the 21M cap, the interest destination, the settlement split, `MaxLongPositionsCeiling`.

A change of `floor_discount_bps` applies to mints from the next block; stored floors do not move. A change of `spot_gap_bps`, `cover_bps` or `yield_margin_bps` never closes a position: the first two are read at a mint or a partial close only, the third at each accrual.

## 7. Storage, calls, events, errors

**Storage (pallet-lending).** `IsShortingEnabled`, `LongsEnabled`; the four parameter groups and their `Pending…` twins; `Positions` with `Leg::Short { minted, proceeds, floor }`; `PositionsByNetuid`, `Custody`, `HolderPositions`, `SwappedOutAt`, `PositionCount`, `LongPositionCount`, `TotalPositions`; `SyntheticOutstanding`, `ResidualAlpha`; `DissolvingSubnets: Dissolving { lending_alpha, settled_tao }`, `DissolutionSettlements: Settlement { stage, at, price, cursor }` with `stage ∈ { Settling, Retrying, Done }`, `SettlementRetry`; `LongLockedAlpha`, `LongLiftedTao`; `Due`, `NextDue`, `InterestRetry`; `BlockNetMinted`, `BlockNetLifted`. **pallet-subtensor:** `SubnetSlowPrice`, `SlowPriceTimeConstant`.

**Calls.** `open_short`, `increase_short`, `add_collateral`, `close_short`; root: `set_is_shorting_enabled` (index 20), `set_longs_enabled`, `set_lending_params`, `set_short_params`, `set_long_params`, `set_dereg_params`, `force_settle_short`. The three group setters take the v2.2 groups, so `transaction_version` is 3.

**Events changed.** `InterestCharged { .., burned, rate_bps }`; `ShortSettledOnDissolution { who, netuid, price, paid, recycled }` (`price` = `S_dereg`, `paid` the market part); `ShortSettlementForced { .., price, paid, recycled }`; `ShortSettlementWrittenOff { .., price, paid, recycled, refunded, left_in_custody, custody, error }`.

**Errors added.** `SubnetIsPruneCandidate`, `SpotBelowFloor`, `SpotBelowSlowPrice`, `PoolAlphaExceedsOutside`. Removed: `SettlementRateNotRead`, `PriceRingMissing`.

**Views.** The market view reports `spot`, `slow` and `rate_floor_bps` (the base of the subnet's curve now); the open and increase quotes report `spot_after` and `floor`, and fail with the gate's error.

**Migration.** `MigrateToV2` (storage version 2): clears the deleted storages, moves the parameter groups to their v2.2 layouts with the launch values for the new fields, moves `Enabled` to `IsShortingEnabled`, gives every open short floor 0, and re-encodes the records of a dissolution under way: one that had not read its rate restarts its settlement at the slow price; one that had keeps its rate as its price and its cursor. pallet-subtensor seeds `S`. A chain that ran the first v2.2 build's migration (task A, before spec 500) must be re-forked.

## 8. Invariants

Checked in try-state where marked (T) and in tests.

* **I1** (T) Σ `minted` over a subnet's shorts = `SyntheticOutstanding`.
* **I2** Alpha is minted only by a short open or increase and burned only by a short close. Default and dissolution move `q` between counters and burn nothing.
* **I3** (T) Custody TAO = Σ (collateral + proceeds + deposit).
* **I4** Every open and increase ends with `C + P ≥ M × max(P, q × S)` for the acting position; a partial close with that or `u` not higher. No other position is re-checked.
* **I5** After a scheduled charge no position has `C = 0` with interest due.
* **I8** (T) A dissolution settles each short exactly once; a short of a dissolving subnet is settled, ahead of the walk, or queued; market + excess + refund = `C + P`; market ≤ `q × S_dereg`; the pot is not paid while the retry queue is non-empty.
* **I19** Interest charged = TAO recycled; no interest reaches `SubnetTAO`.
* **I23** (T) `apr ≤ min(max(apr, y + m), cap) ≤ rate ≤ cap` at every accrual, from that block's `S`, `C`, `P` and `y`, read before the touch changes them.
* **I26** (T) Parameters within bounds, live and pending; a tightening is never applied before its block.
* **I29** A mint succeeds only if gates (a) to (d) pass on the pool its sale leaves, and stores `floor = (1 − d) × min S of the other live subnets`, blended by `q` on an increase. No call but a mint changes a stored floor.
* **I30** The owner refund and every holder payout of a dissolved subnet equal those of the same subnet with no lending; the stakers receive the market parts on top; total issuance falls by the recycled excess and interest.

## 9. Decisions and known limits

1. **Floors at the upgrade.** Open shorts get floor 0 and settle at `S`.
2. **Floor reference.** The minimum runs over every other live subnet as lending reads `S`, immune and not-yet-started subnets included, while the prune ranking skips immune subnets and ranks unstarted ones at zero. The floor can therefore sit below the `S` of the subnet deregistration would take next; it is never above it.
3. **Gates (b) and (c) and the fee.** They read the simulated spot after the sale of `q`. When the block has an author the sale's fee alpha is sold into the pool as well, which leaves the real spot lower by about `2 × fee × q / SubnetAlphaIn` of itself (a few parts per million at the 1% per-block mint limit). Gate (d) counts that alpha.
4. **Payment order when short.** Market part, then excess (section 5).
5. **Yield on an idle subnet.** `SubnetAlphaOutEmission` keeps its last value when a subnet stops receiving emission, so `y` is forced to 0 for a subnet outside `get_subnets_to_emit_to`.
6. **Raising `yield_margin_bps`** is a tightening and waits the rate delay; a rise in `y` itself is not a parameter change and applies at the next accrual.
7. **Emission-set gate.** Kept; whether to delete it is a separate decision (section 4).
8. **Longs.** On hold; no long behaviour changed beyond reading `S`.
