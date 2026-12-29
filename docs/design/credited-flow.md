---
title: "Credited flow and emission ranking"
description: "Subnet-level LIFO credited flow, composable 3-stage emission gate, and read-only runtime APIs."
---

# Credited flow

At the release-509 upgrade (`spec_version = 509`) — and on fresh genesis chains —
`start_flow()` records the block in `FlowStartBlock`, initializes every live
non-root subnet at `FlowNet = 0` and `FlowUnmatured = 0` (no seeding from
historical trades or positions), snapshots each pre-upgrade subnet's aged
`SubnetLocked` from `NetworkRegisteredAt` once into `SubnetInitialFunding`, and
sets `FlowGateEnabled = false`. Registration initializes the same counters.
Dissolution removes totals and initial funding before netuid reuse. Re-running
the upgrade leaves history and activation unchanged.

Only a root dispatch of `AdminUtils.sudo_enable_flow_gate` enables Stage 3.
It clears the cached price bar once, preserving all flow history. There is no
timer or automatic activation.

## Reading a subnet

`SubnetInfoRuntimeApi` (`#[api_version(5)]`) exposes four read-only queries (all
also exposed via JSON-RPC `subnetInfo_*`):

* `get_credited_flow(netuid)` / `subnetInfo_getCreditedFlow(netuid, at?)` →
  `(Option<u64>, bool, i128, u128, i128)`: start block, `FlowGateEnabled`,
  decayed net RAO, unmatured RAO (`U64F64` bits), and signed credited RAO
  (`I96F32` bits).
* `get_all_credited_flow()` / `subnetInfo_getAllCreditedFlow(at?)` →
  `Vec<(NetUid, i128, u128, i128, u16)>`: batch `(netuid, N, U_bits, R_bits, flow_rank)`
  for every active non-root subnet; assigns 1-based `flow_rank` to the exact
  same emission-eligible, `SubnetEmissionEnabled == true`, positive Stage-2
  weight set that live Stage 3 ranks (and `0` for unranked subnets).
* `get_emission_gate_info(netuid)` / `get_all_emission_gate_info()` →
  `Option<EmissionGateInfo>` / `Vec<EmissionGateInfo>`: pure read-only per-stage
  inspection of all 3 pipeline stages (`raw_price`, `unmatured_u`,
  `initial_funding_u`, `effective_price`, `price_gate_mult`, `flow_rank`,
  `flow_gate_mult`, `final_weight`), sharing `evaluate_emission_gate` with
  `get_shares` without mutating `EmissionGateBar`.
* `get_flow_params()` / `subnetInfo_getFlowParams(at?)` → `FlowParams`:
  single-call snapshot of all live flow and gate knobs.

All views project lazily without writing. Raw `FlowNet`, `FlowUnmatured`, and
`SubnetInitialFunding` store subnet-level state at their last touch (there is
no per-wallet `FlowPosition` map). A missing net has zero values.

## Emission gate (composable 3-stage pipeline)

Emission shares are computed by a composable 3-stage multiplicative pipeline
where each stage is independently root-toggleable:

```text
maybe_matured(price)  ×  maybe_gated_price(p_eff)  ×  maybe_gated_flow(flow)
```

1. **Stage 1 — `maybe_matured(price)` (`FlowPriceMaturityLambda`, default `0` = off; `FlowPriceLiquidityK`, default `0` = off):**
   Runs over all `subnets_to_emit_to`. When `FlowPriceMaturityLambda > 0` and/or
   `FlowPriceLiquidityK > 0`, discounts each subnet's EMA price output before
   normalization:
   - When `K == 0` (`FlowPriceLiquidityK == 0`):
     `p_eff_i = p_i * max(0, 1 - lambda * min(U_i, tau_i) / tau_i)` (exact no-op vs prior code).
   - When `K > 0` and `tau_i == 0`: `p_eff_i = 0`.
   - When `K > 0` and `tau_i > 0`:
     `p_eff_i = p_i * max(0, tau_i - lambda * min(U_i, tau_i)) / (tau_i + K)`
     `= p_i * max(0, 1 - lambda * min(U_i, tau_i) / tau_i) * (tau_i / (tau_i + K))`,
     where `tau_i = SubnetTAO(i)` (in rao), `K = FlowPriceLiquidityK` (in rao),
     and `U_i = FlowUnmatured(i).withheld + pending_initial_funding(i)`.
     The `tau_i + K` denominator is computed in `u128` so it never overflows
     (even at `tau_i = K = u64::MAX`). When `lambda == 1`, a flash buy that raises
     both `tau_i` and `U_i` by `delta` leaves the numerator `tau_i - min(U_i, tau_i)`
     unchanged while growing the denominator `tau_i + K`, so it cannot raise
     effective price.
   `SubnetMovingPrice` and `root_sell_flag`'s raw moving-price sum are untouched.
   When `lambda == 0`, `K == 0`, and `FlowGateEnabled == false`, returns via the
   fast path before reading any flow, funding, or reserve storage.
2. **Stage 2 — `maybe_gated_price(p_eff)` (`PriceGateEnabled`, default `true`):**
   Runs over all `subnets_to_emit_to`. When `true`, runs the release-508 Hill
   price gate (`EmissionBarRank`, `EmissionBarQuantile`, `EmissionGateExponent`)
   on Stage-1 shares. When `false`, skips it (multiplier `= 1`) and leaves
   `EmissionGateBar` untouched. Root toggles it via
   `AdminUtils.sudo_set_price_gate_enabled` (`call_index 155`).
3. **Stage 3 — `maybe_gated_flow(flow)` (`FlowGateEnabled`, default `false`):**
   Starting in release 600, rank emission-eligible subnets with `SubnetEmissionEnabled` and positive
   Stage-2 weight by `R / sqrt(SubnetTAO)`, highest first. Here `R` is signed
   credited TAO and `SubnetTAO` is the current pool reserve used in Stage 1.
   With zero reserve, positive flow scores positive infinity and negative
   flow scores negative infinity. Zero flow always scores zero. Break all
   ties by ascending netuid. Disabled subnets take no rank and receive zero.
   Read-only views report these ranks even when the gate is off.

   The gate multiplies each eligible
   subnet's Stage-2 weight `w_i` by the rank sigmoid:
   `final_i = w_i * g(r_i) / sum_j (w_j * g(r_j))`,
   `g(r) = 1 / (1 + exp((r - K) / T))`.
   When `false`, skips Stage 3 (multiplier `= 1`).

The upgrade default `(lambda = 0, K = 0, PriceGateEnabled = true, FlowGateEnabled = false)`
is bit-for-bit identical to release 508.

* Default `T = 50` ranks (`U64F64::from_num(50)`, slope `-1 / (4T) = -0.005000`).
  At `K = 48`: `g(1) = 0.719100`, `g(32) = 0.579324`, `g(48) = 0.500000`,
  `g(64) = 0.420676`, `g(96) = 0.276878`, `g(132) = 0.157095`. Earlier
  release-508 Hill-slope calibrations on block 9,731,873 gave `T = 24.594224`
  (literal 508 over 135 positive shares) and `T = 9.067716` (132 enabled only).
* If all Stage-3 weighted shares underflow to zero, Stage-2 weights are restored
  (renormalized over enabled subnets) and `flow_gate_mult` is reported as `1`.

## Reserve cap on emission

`EmissionReserveCap` (default: both rates `0` = off) bounds what a subnet receives after
the three stages and after disabled subnets are removed:

```text
cap_i = first_bps / 10,000 * min(tau_i, first_tranche)
      + rest_bps  / 10,000 * max(tau_i - first_tranche, 0)   per day
```

`tau_i` is the pool reserve of Stage 1. Emission above a subnet's cap goes to the subnets
below theirs, in proportion to their own emission, so the block total is unchanged. If
every emitting subnet is capped, the remainder is recycled or burned under
`TaoRemovalMode`.

The stages decide each subnet's share; the cap decides how fast a subnet can be paid
relative to the TAO in its pool. The higher first rate lets a small pool grow from
ordinary demand. It covers a fixed amount of TAO, so a larger deposit earns only
`rest_bps` on what it adds: at 200 / 50 bps and 300 TAO, a 5,000 TAO flash buy raises the
cap by 25 TAO a day. Unmatured TAO still lowers a subnet's share in Stage 1; the cap counts
the whole reserve, so a new pool is not held at zero while its registration funding
matures.

The cap cannot tell an owner who holds most of the alpha from outside demand; it limits
what that position can earn. Splitting a deposit across subnets gains at most the
first-tranche premium per subnet, `(first_bps - rest_bps) * first_tranche`, and each of
them costs a registration.

`EmissionGateInfo.final_weight` reports the share before the cap.

## Why pool size matters

The flow gate rewards subnets that attract and retain TAO. A withdrawal
of 100 TAO matters more to a pool holding 1,000 TAO than to one holding
100,000. Ranking by raw TAO alone treats those withdrawals equally.
Dividing by the full reserve gives very small pools a large advantage
for modest inflows. The square root balances the amount of TAO retained
with the size of the pool.

**Ranking score = credited TAO ÷ √(current pool TAO)**

Consider two subnets with the same credited flow of −100 TAO. With 1,000
TAO in reserve, the score is −3.16. With 100,000 TAO, it is −0.32. The
larger pool ranks higher. With +100 TAO of credited flow, the smaller pool
ranks higher. A 100-fold difference in pool size changes the magnitude of
the score tenfold.

Only the order used by the flow gate changes. Credited TAO stays in TAO.
The gate uses rank, and the price calculation and both gates still determine
the final emission share. A higher rank alone does not guarantee a larger
payout. Adjusting for size cannot establish genuine customer revenue,
prevent all manipulation or solve inactivity.

Retained stake, qualifying locks and demand for gamma can offset selling
pressure. Stake earns credit as it matures. Standalone locks give no
immediate credit. The atomic buy-and-lock bonus defaults to zero. Spending
TAO on gamma counts once, with no extra credit for spending the gamma.

### Comparing inflows

Let `R` be signed credited TAO and `P` be the current `SubnetTAO` reserve
used for matured pricing. Consider three eligible pools at the same block.
Both amounts are in TAO.

| Reserve P | Credited flow R | R / P | V600 score R / sqrt(P) |
| ---: | ---: | ---: | ---: |
| 1,000,000 | 1,000 | 0.1% | 1 |
| 10,000 | 200 | 2% | 2 |
| 100 | 5 | 5% | 0.5 |

Raw flow favors depth. At a fixed percentage of reserves, credited flow
grows linearly with pool size. The largest pool wins on 0.1% inflow even
though the middle pool attracts 2% of its reserve. Full normalization by
`P` reverses the bias in the capital required to compete. Just 5 TAO gives
the smallest pool the highest percentage.

For positive reserves, `R / sqrt(P)` is the geometric mean of raw flow
and proportional flow when both are positive. At a fixed score, required
inflow grows sublinearly with depth. A pool 100 times as deep needs 10
times the inflow to tie, compared with equal inflow under raw ranking or
100 times the inflow under percentage ranking. The middle pool wins here
because its demand is substantial both in TAO and relative to pool depth.

### Exact signed ordering

Compare the signs first, with positive above zero above negative. For two
nonzero flows of the same sign, let `a` and `b` be their signed I96F32
bits and `P_a` and `P_b` their reserves in rao. Compare `|a|² × P_b`
against `|b|² × P_a`. The larger product wins for positive flows. The
smaller product wins for negative flows, so equal outflows rank higher
in deeper pools and always remain below zero. Common unit factors cancel.

Unsigned magnitudes include `i128::MIN` safely. Squares fit in U256
(at most 2^254), and multiplying by a u64 reserve gives a product below
2^318, computed in U512. The runtime uses neither floating point nor a
square root. Cross multiplication puts positive flow at zero reserve first
and negative flow at zero reserve last. Same-sign infinities tie. Zero
flow always scores zero, even in an empty pool. Lower netuid wins all ties.

Only the order changes. Credited TAO and its counters, eligibility, price
gate, maturity, bonuses, the `EmissionBarRank` midpoint and the default
temperature of 50 stay unchanged. Activation defaults remain price gate
on, maturity discount zero and flow gate off. `FlowLockBonusBps`,
`FlowBurnBonusBps` and `PoolLiquidityTaxBps` all default to zero.
The score selects a rank
and never enters the emission denominator directly.

## Subnet-level LIFO accounting

`FlowNet` (`N`) is the signed net in RAO and `FlowUnmatured` holds pure
subnet-level `(last, withheld, covers, new_covers)`. Reported unmatured `U`
and both RPC and gate use `U = withheld` only (covers do not mature) and
`R = N − U`. For a fresh purchase `A`, `d = exp(−t / τd)` (`τd = 432,000`
blocks = 60d) and `m = exp(−t / τm)` (`τm = 216,000` blocks = 30d):
`N = A d`, `U = A d m`, `R = A d (1 − m)`.

Each rate change checkpoints the old integrated clock in `FlowDecayCheckpoint`
or `FlowMaturityCheckpoint`. Signed decay uses a widened product and rounds
toward zero to whole RAO.

| Source | Up-front credit | Unmatured `U` & bonus |
| --- | --- | --- |
| Stake buy, root basket buy, or bonded registration collateral | 0% (`DeltaR = 0`) | `N += c`, `U.withheld += c`; ramps on `FlowMaturityRate`. |
| Sell, unstake, block-author alpha-fee swap, or cross-subnet swap | Immediate debit `N -= c` | Subnet-level LIFO: retires `min(U.withheld, c)` from `U.withheld`. |
| Conviction locks (standalone `lock_stake`) | No flow event | Pure subnet-level `U`; locking pre-existing stake does not accelerate `U` or earn a bonus. |
| Atomic buy-and-lock (`add_stake_and_lock`, `call_index 180`) | Normal `flow_buy` + `bonus_rao(tao_spent, FlowLockBonusBps)` in `FlowNet` | Locks 100% of newly acquired `alpha_out` under the existing conviction lock system (decaying or perpetual). Bonus applies strictly to actual `tao_spent` (after fees/partial fill) without touching `U.withheld`. Fully transactional: lock failure reverts the buy. |
| Gamma direct mint or target buy of emission conversion | Irreversible alpha burn, 100% of actual TAO fill | `N += c + scaled(c, FlowBurnBonusBps)` immediately; `U` unchanged. Source emission sale debits `flow_borrow_out` (does not retire `U.withheld`), so circular gamma routing cannot mint credited flow from each other's pending inflows. |
| Alpha burn, mint gamma from stake, recycle, or terminal basket write-off | Valued at current realizable TAO `v = lending_sim_sell(net, alpha)` | Retires `min(U.withheld, v)` LIFO and credits `scaled(v, FlowBurnBonusBps)` immediately into `FlowNet`. |
| Registration burn | 100% of burned TAO | `N += c + scaled(c, FlowBurnBonusBps)` immediately. |
| Buy long (open, close, default) | Pool-financed, zero principal flow | Interest sales debit `flow_out`. |
| Cash borrow long | Lift debits `FlowNet` by `-L` only (`flow_borrow_out`, `U` unchanged) | Repayment (`flow_borrow_repay`) credits `FlowNet` directly by `min(paid, decayed_cap)` without adding to `U`. |
| Mint or Lift short | Open debits `FlowNet` by `-proceeds` only (`flow_borrow_out`, `U` unchanged) | Close/default (`flow_cover`) credits `+C` to `N` (restoring `R`) and records `+C` in `U.covers` under the decayed cap for the short open-interest limit only. |
| Transfers, coldkey swaps, lending collateral custody | No flow event | Subnet-level `U` is unaffected; coldkey swap still moves `ShortFlowOpened` / `LongFlowOpened`. |
| Subnet registration / dissolution | Starts at `0`; `SubnetInitialFunding` records price-only seed | Cleared on dissolution and before netuid reuse. |

### Covers and short churn

For a tracked opening debit `B`,
`C = min(payment, B × d since open × min(FlowCoverCapBps, 10,000) / 10,000)`.
Effective cover credit never exceeds 100% of the remaining opening debit.
* **Shorts (`flow_cover`):** credits `+C` to `N` (so closing restores `R`,
  matching cash-borrow repay) and records `+C` in `U.covers`. Covers do not
  enter reported `U` or subtract from `R`. Pending short covers still count
  toward the short open-interest cap (`short_cap_counted`) from the following
  block, never toward `short_rate_bps` utilisation. A tracked voluntary close
  pays base APR on opening principal for the unserved part of
  `FlowShortMinHold`; both voluntary close and `default_short` snapshot
  `pos.proceeds` before interest write-downs.
* **Cash borrow longs (`flow_borrow_repay`):** credits `FlowNet` directly by `C`
  without adding to `U`, and `open_long` debits `FlowNet` without shrinking `U`.

### Root parameters

All indices are local to `AdminUtils` unless marked `Lending`.

| Storage | Default | Mathematical limit | Index | Extrinsic |
| --- | ---: | --- | ---: | --- |
| FlowNormExponent (legacy) | 1 | U64F64 | 82 | sudo_set_tao_flow_normalization_exponent |
| EmissionBarQuantile | 0.61 | U64F64 | 100 | sudo_set_emission_bar_quantile |
| EmissionGateExponent | 3 | U64F64 | 101 | sudo_set_emission_gate_exponent |
| EmissionBarRank | 32 | u16 | 102 | sudo_set_emission_bar_rank |
| FlowGateEnabled | false | enable once | 143 | sudo_enable_flow_gate |
| FlowDecayRate | 432,000 | nonzero u64 | 144 | sudo_set_flow_decay_rate |
| FlowMaturityRate | 216,000 | nonzero u64 | 145 | sudo_set_flow_maturity_rate |
| FlowCoverCapBps | 10,000 | u64 (credit uses `min(value, 10,000)`) | 148 | sudo_set_flow_cover_cap_bps |
| FlowShortMinHold | 50,400 | u64 | 149 | sudo_set_flow_short_min_hold |
| FlowPendingCoverBps | 10,000 | u64 | 150 | sudo_set_flow_pending_cover_bps |
| FlowBurnBonusBps | 0 | u64 | 151 | sudo_set_flow_burn_bonus_bps |
| FlowGateTemperature | 50 ranks | nonzero U64F64 | 153 | sudo_set_flow_gate_temperature |
| FlowPriceMaturityLambda | 0 (dormant) | U64F64 | 154 | sudo_set_flow_price_maturity_lambda |
| PriceGateEnabled | true (508 parity) | bool | 155 | sudo_set_price_gate_enabled |
| FlowLockBonusBps | 0 | u64 | 156 | sudo_set_flow_lock_bonus_bps |
| FlowPriceLiquidityK | 0 (dormant) | u64 (rao TAO) | 164 | sudo_set_flow_price_liquidity_k |
| EmissionReserveCap.first_tranche, first_bps, rest_bps | 0 / 0 / 0 (dormant) | u64 (rao TAO), u16, u16 (bps per day); `first_bps >= rest_bps` | 165 | sudo_set_emission_reserve_cap |
| ShortParamsStore.cover_bps, max_short_share_bps, max_short_duration_blocks | 40,000 / 100 / 50,400 | `cover_bps >= 10,000`; `u32` for rest | Lending 11 | set_short_params |
| LendingParamsStore.min_notional, apr_bps, yield_margin_bps, rate_cap_bps, charge_interval_blocks | 10 billion RAO / 1,800 / 500 / 20,000 / 1,800 | u64 then u32 each | Lending 12 | set_lending_params |
| LongParamsStore.dump_cover_bps, max_long_share_bps, max_long_duration_blocks, apr_bps, rate_cap_bps | 10,000 / 100 / 50,400 / 1,800 / 20,000 | u32 each | Lending 15 | set_long_params |
| ShortYieldPerRootProportion | 2 | u32 | Lending 18 | set_short_yield_per_root_proportion |
| LongYieldPerRootProportion | 2 | u32 | Lending 19 | set_long_yield_per_root_proportion |

The conviction defaults are `934,866` blocks for `UnlockRate` and `934,866` for
`MaturityRate` (matching `main` and release 508; mainnet already stores
`311,622` on-chain for `MaturityRate`).
