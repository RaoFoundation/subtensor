---
title: "Release 509 credited flow"
description: "Collection, maturity, query encoding and the root cutover for subnet emissions."
---

# Credited flow

The first upgrade records the block in `FlowStartBlock`, initializes every live
non-root subnet at zero and sets `FlowGateEnabled` to false. No previous trades
or positions are imported. Registration initializes the same counters. Dissolution
removes totals and the metered cleanup clears positions before reuse. Re-running
the upgrade leaves history and activation unchanged.

Only a root dispatch of `AdminUtils.sudo_enable_flow_gate` enables the gate.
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
  for every active non-root subnet using the exact on-chain ranking and
  ascending-`NetUid` tie-breaking.
* `get_emission_gate_info(netuid)` / `get_all_emission_gate_info()` →
  `Option<EmissionGateInfo>` / `Vec<EmissionGateInfo>`: pure read-only per-stage
  inspection of all 3 pipeline stages (`raw_price`, `unmatured_u`,
  `initial_funding_u`, `effective_price`, `price_gate_mult`, `flow_rank`,
  `flow_gate_mult`, `final_weight`), sharing the exact computation helper as
  `get_shares` without mutating `EmissionGateBar`.
* `get_flow_params()` / `subnetInfo_getFlowParams(at?)` → `FlowParams`:
  single-call snapshot of all live flow and gate knobs.

All views project lazily without writing. Raw `FlowNet`, `FlowUnmatured`, and
`SubnetInitialFunding` store subnet-level state at their last touch (there is
no per-wallet `FlowPosition` map). A missing net has zero values. Check subnet
existence separately.

## Emission gate (composable 3-stage pipeline)

Emission shares are computed by a composable 3-stage multiplicative pipeline
where each stage is independently root-toggleable:

```text
maybe_matured(price)  ×  maybe_gated_price(p_eff)  ×  maybe_gated_flow(flow)
```

1. **Stage 1 — `maybe_matured(price)` (`FlowPriceMaturityLambda`, default `0` = off):**
   When nonzero, discounts each subnet's EMA price output inside
   `get_shares_price_ema_with_total` before normalization:
   `p_eff_i = p_i * max(0, 1 - lambda * min(U_i, tau_i) / tau_i)`.
   When `0`, returns via the original path before reading any flow, funding, or
   reserve storage.
2. **Stage 2 — `maybe_gated_price(p_eff)` (`PriceGateEnabled`, default `true`):**
   When `true`, runs the release-508 Hill price gate (`maybe_update_emission_gate_bar`
   + `apply_emission_gate` with `EmissionBarRank`, `EmissionBarQuantile`, and
   `EmissionGateExponent`) on the Stage-1 shares. When `false`, skips the price
   gate (multiplier `= 1`) and leaves `EmissionGateBar` untouched. Root toggles
   it via `AdminUtils.sudo_set_price_gate_enabled` (`call_index 155`).
3. **Stage 3 — `maybe_gated_flow(flow)` (`FlowGateEnabled`, default `false`):**
   When `true`, excludes emission-disabled subnets from ranking (they stay at
   zero for the alpha output path) and multiplies each eligible subnet's Stage-2
   weight `w_i` by the pure rank sigmoid:
   `final_i = w_i * g(r_i) / sum_j (w_j * g(r_j))`,
   `g(r) = 1 / (1 + exp((r - K) / T))`.
   When `false`, skips Stage 3 (multiplier `= 1`).

The upgrade default `(lambda = 0, PriceGateEnabled = true, FlowGateEnabled = false)`
is bit-for-bit identical to release 508.

* `EmissionBarRank` sets the one-based midpoint K (default 32; mainnet 48).
  For Stage 2 (Hill gate), `EmissionGateBar` is the Kth largest positive share
  (or `EmissionBarQuantile` when `K == 0`), recomputed every 360 blocks with
  steepness `EmissionGateExponent` (h, default 3).
* For Stage 3 (flow rank sigmoid), eligible subnets with positive Stage-2
  weight are ordered by descending signed credited flow `FlowNet - FlowUnmatured`
  projected to this block (signed i128 Q96.32 bits), breaking ties by ascending
  netuid, to obtain 1-based rank `r_i`.
* `K = EmissionBarRank` (mainnet 48) is the midpoint: `g(K) = 0.5` exactly,
  tending to `1` for `r < K` and `0` for `r > K`. Flow magnitude never weights
  payouts. Zero price shares remain zero.
* `T = FlowGateTemperature` (in ranks, `U64F64`, must be nonzero) controls the
  transition width. The sigmoid slope at `r = K` is `-1 / (4T)`. Very large `T`
  approaches Stage-2 weights; very small `T` approaches a hard top-K cutoff.
  Fixed-point evaluation computes only `exp(-|r - K| / T)` with an exponent
  clamp at 40 and reflects around `K`, using saturating arithmetic.
* Default `T = 50` ranks (`U64F64::from_num(50)`, slope `-1 / (4T) = -0.005000`).
  At `K = 48`: `g(1) = 0.719100`, `g(32) = 0.579324`, `g(48) = 0.500000`,
  `g(64) = 0.420676`, `g(96) = 0.276878`, `g(132) = 0.157095`. Earlier
  release-508 Hill-slope calibrations on the spec-507 mainnet snapshot
  (block 9,731,873) gave `T = 24.594224` ranks (literal 508 over 135 positive
  shares) and `T = 9.067716` ranks (132 emission-enabled subnets only);
  governance can adjust `T` via `AdminUtils.sudo_set_flow_gate_temperature`.
* If all weighted prices underflow to zero (e.g. `K = 0` with tiny `T`), the
  Stage-2 weights are restored so no emission is stranded. Zero total moving
  price still gives zero allocation.

### Maturity-weighted emission price discount (dormant)

`FlowPriceMaturityLambda` (`U64F64`, default `0`) optionally discounts each
subnet's EMA price output inside `get_shares_price_ema` before normalization:

```text
p_eff_i = p_i * max(0, 1 - lambda * min(U_i, tau_i) / tau_i)
```

where `tau_i = SubnetTAO(i)` and `U_i` is the sum of:

1. Decayed unmatured liquid stake (`FlowUnmatured.withheld`, excluding pending
   covers and irreversible burns).
2. Price-only pending initial pool funding (`SubnetInitialFunding`), which
   records the actual TAO deposited into `SubnetTAO` at subnet registration
   (`(amount_rao, (decay_clock, maturity_clock))`) and ages on the exact same
   `FlowDecayRate` and `FlowMaturityRate` clocks. For existing subnets
   registered before upgrade (`SubnetInitialFunding` absent), the runtime lazily
   ages `SubnetLocked(i)` from `NetworkRegisteredAt(i)` on both clocks so old
   established pools contribute ~0 while recently registered pools carry their
   true remaining pending seed without any migration. Dissolution clears
   `SubnetInitialFunding` so reused netuids start clean. Initial pool funding
   never enters `FlowNet`, `FlowUnmatured`, or `CreditedFlow` and never affects
   flow ranking.

`SubnetMovingPrice` storage and all other `get_moving_alpha_price` consumers
are untouched. A failed division (`tau_i == 0`) treats the ratio as `1`. When
`lambda == 0` (the launch default), `get_shares_price_ema` returns via the
original path before reading any flow, funding, or reserve storage, keeping
emissions bit-for-bit unchanged. Root sets `lambda` via
`AdminUtils.sudo_set_flow_price_maturity_lambda` (`call_index 154`, full
`U64F64` range with saturating arithmetic).

## Exposure accounting

N is the signed net in RAO and U is the sum still awaiting maturity. The RPC
and gate both use R = N − U. Raw `FlowNet` includes outside fills and
irreversible burn bonuses. The read projection adds earned reversible
bonuses to N. A fill excludes fees and unspent input.

For a fresh purchase A, let d = exp(−t / τd) and m = exp(−t / τm). At
the defaults τd is 432,000 blocks (60 days) and τm is 216,000 blocks (30 days).
If f is the fraction guaranteed up front, base N = A d, U = A (1 − f) d m
and R = A d [1 − (1 − f) m]. A held position approaches 100% of its
**remaining** exposure. Its absolute credit still decays.

Each rate change checkpoints the old integrated clock in
`FlowDecayCheckpoint` or `FlowMaturityCheckpoint`. Untouched positions and
subnet totals advance lazily across any number of changes. Signed decay uses
a widened product and rounds toward zero to whole RAO. Fixed-point precision,
exponential underflow and 10,000 basis points per unit are arithmetic conventions.

| Source | Guaranteed exposure and up-front credit | Remaining ramp and bonus |
| --- | --- | --- |
| Stake buy or root basket buy | Sellable immediately, 0% | Full fill ramps with `FlowStakeBonusBps`. Basket alpha remains withdrawable. |
| Decaying conviction | Unlock schedule guarantees f = τu / (τu + τd) | (1 − f) ramps with `FlowDecayingLockBonusBps` on the locked exposure. |
| Perpetual conviction | Can switch off immediately, same f | Same ramp with `FlowPerpetualLockBonusBps`. Switching modes replaces the bonus only. |
| Gamma direct mint or target buy of emission conversion | Irreversible alpha burn (`buy_and_burn_alpha`, zero withdrawable stake), 100% of the actual TAO fill | `FlowBurnBonusBps` immediately. Debit the conversion source separately. |
| Alpha burn, mint gamma from stake or recycle | 100% of the decayed purchase slice | Remove the slice’s U and replace any reversible bonus with `FlowBurnBonusBps`. No second principal credit. |
| Registration | Burn 100%, bonded share 0% | `FlowBurnBonusBps` on burn, `FlowStakeBonusBps` on the ramping bond. Zero total alpha or zero lock alpha counts entirely as burn. |
| Gamma moves, deposit, withdrawal or bridge | No new pool fill | No new credit. Gamma can pay for services and cannot be redeemed for pool stake. |
| Sell, unstake or cross-subnet swap | Immediate debit of payout | Retire sold share of U and bonus. A swap records a purchase on the destination. |
| Buy long | Pool-financed, zero principal flow on open, close or default | Interest sales debit the payout. No principal bonus. |
| Cash borrow long | Debit lifted TAO paid to holder at once | Repayment ramps from 0% under the decayed cap. Default earns no repayment credit. |
| Mint or Lift short | Debit sale proceeds at once | Close and default ramp from 0% under the cap. Neither short nor loan repayment attracts a bonus. |
| Lending collateral | No new exposure | Move proportional mass into separate custody buckets, retire interest and default slices, return the rest. |
| Transfers and swaps of coldkeys | No new exposure | Move proportional or complete purchase buckets, rebase incoming lock bonuses to destination mode. Coldkey swaps also move lending opening clocks. Hotkey moves under one coldkey have no effect. |
| Subnet lifecycle | Begin at zero | Clear on dissolution and before reuse. |

### Conviction and bonuses

Integrating the guaranteed locked fraction exp(−t / τu) against the
forgetting kernel exp(−t / τd), then dividing by the kernel integral τd,
gives f = τu / (τu + τd). The runtime reads live `UnlockRate` and
`FlowDecayRate` for each lock. With 934,866 and 432,000 blocks, 1,000 RAO
of fresh liquid U earns about 684 RAO immediately. Natural unlock and expiry
have no extra event. Only the holder's liquid U can be accelerated. Already
earned stake keeps its stake bonus. Owner-cut auto-locks earn nothing and
relocking unlocked alpha cannot accelerate the same purchase twice.

A bonus b adds b / 10,000 times earned base credit. Separate principal and
pending bonus masses age with d and d m respectively. Products use widened
saturating arithmetic. Sales and early exits retire both proportionally.
New settings apply to new purchases or locks. A mode switch rebases the
surviving lock bonus at the destination setting without changing base N or U.
A same-block stake purchase and full sale at equal fills earn zero even at
the largest stake bonus.

**Governance advisory.** Selling X and immediately buying X back into either
lock mode yields X [(1 + b / 10,000) f − 1] before fees. This becomes
positive above τd / τu, about 46.21% at defaults (4,621 bps is the first
whole-bps value above break-even). It requires committing real stake.

Advisory (break-even sim, 60d/30d, mainnet replay): gamma burns already buy and hold a near-cutoff gate slot for less than the slot's emission at bonus 0 (top-48 R spread ~1,050 TAO; ~17.5 TAO/day of burn reaches rank 1 for ~37 TAO/day of emission), so any positive bonus is a pure subsidy. Not enforced; root is trusted.

### Covers and short churn

For a tracked opening debit B, C = min(payment, B × d since open ×
FlowCoverCapBps / 10,000). Add C to both N and U. Closing leaves R unchanged.
At default scale an equal same-block round trip leaves R = −B d m. A
pre-collection position has no opening debit and earns no cover. Raising
the scale above 10,000 can credit more than the surviving debit.

Pending short covers count toward open interest from the following block.
The existing same-block reservation already includes the full opening
principal. Loans never consume short capacity. A tracked voluntary close
pays base APR on opening principal for the unserved part of the minimum
term, rounded up and burned from custody. Accrued interest still applies.
Forced closes and defaults pay no surcharge. The quote uses the same rules.

### Root parameters

All indices are local to AdminUtils unless marked Lending. Unsigned ranges
include zero except where indicated. Only zero clock denominators are
rejected. Very high rates can effectively freeze decay and very small ones
can erase history. Extreme charges or reserve settings can make lending
unusable. Position checks for balances, nonzero lifts and pool reserves
still apply. A zero charge interval schedules every block.

| Storage | Default | Mathematical limit | Index | Extrinsic |
| --- | ---: | --- | ---: | --- |
| FlowNormExponent (legacy) | 1 | U64F64 | 82 | sudo_set_tao_flow_normalization_exponent |
| EmissionBarQuantile | 0.61 | U64F64 | 100 | sudo_set_emission_bar_quantile |
| EmissionGateExponent | 3 | U64F64 | 101 | sudo_set_emission_gate_exponent |
| EmissionBarRank | 32 | u16 | 102 | sudo_set_emission_bar_rank |
| FlowGateEnabled | false | enable once | 143 | sudo_enable_flow_gate |
| FlowDecayRate | 432,000 | nonzero u64 | 144 | sudo_set_flow_decay_rate |
| FlowMaturityRate | 216,000 | nonzero u64 | 145 | sudo_set_flow_maturity_rate |
| FlowPerpetualLockBonusBps | 0 | u64 | 146 | sudo_set_flow_perpetual_lock_bonus_bps |
| FlowDecayingLockBonusBps | 0 | u64 | 147 | sudo_set_flow_decaying_lock_bonus_bps |
| FlowCoverCapBps | 10,000 | u64 | 148 | sudo_set_flow_cover_cap_bps |
| FlowShortMinHold | 50,400 | u64 | 149 | sudo_set_flow_short_min_hold |
| FlowPendingCoverBps | 10,000 | u64 | 150 | sudo_set_flow_pending_cover_bps |
| FlowBurnBonusBps | 0 | u64 | 151 | sudo_set_flow_burn_bonus_bps |
| FlowStakeBonusBps | 0 | u64 | 152 | sudo_set_flow_stake_bonus_bps |
| FlowGateTemperature | 50 ranks | nonzero U64F64 | 153 | sudo_set_flow_gate_temperature |
| FlowPriceMaturityLambda | 0 (dormant) | U64F64 | 154 | sudo_set_flow_price_maturity_lambda |
| PriceGateEnabled | true (508 parity) | bool | 155 | sudo_set_price_gate_enabled |
| ShortParamsStore.cover_bps, max_short_share_bps, max_short_duration_blocks | 40,000 / 100 / 50,400 | `cover_bps >= 10,000`; `u32` for rest | Lending 11 | set_short_params |
| LendingParamsStore.min_notional, apr_bps, yield_margin_bps, rate_cap_bps, charge_interval_blocks | 10 billion RAO / 1,800 / 500 / 20,000 / 1,800 | u64 then u32 each | Lending 12 | set_lending_params |
| LongParamsStore.dump_cover_bps, max_long_share_bps, max_long_duration_blocks, apr_bps, rate_cap_bps | 10,000 / 100 / 50,400 / 1,800 / 20,000 | u32 each | Lending 15 | set_long_params |
| ShortYieldPerRootProportion | 2 | u32 | Lending 18 | set_short_yield_per_root_proportion |
| LongYieldPerRootProportion | 2 | u32 | Lending 19 | set_long_yield_per_root_proportion |

The conviction defaults are `934,866` blocks for `UnlockRate` and `934,866` for
`MaturityRate` (matching `main` and release 508; mainnet already stores
`311,622` on-chain for `MaturityRate`). No migration rewrites live conviction
settings or lock records. At upgrade (`spec_version = 509`), `start_flow()`
initializes `FlowNet` / `FlowUnmatured` for live non-root subnets and snapshots
each pre-upgrade subnet's aged `SubnetLocked` from `NetworkRegisteredAt` once
into `SubnetInitialFunding` on checkpointed clocks.
