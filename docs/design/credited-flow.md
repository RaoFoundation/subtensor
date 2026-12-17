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
It invalidates the price bar once, preserving all flow history. The next emission
calculation recomputes the same price-share bar. There is no timer or automatic activation.

## Reading a subnet

`SubnetInfoRuntimeApi_get_credited_flow` and JSON-RPC
`subnetInfo_getCreditedFlow(netuid, at?)` return the SCALE tuple
`(Option<u64>, bool, i128, u128, i128)`. Fields are start block, enabled flag,
decayed net RAO, unmatured RAO in unsigned Q64.64 bits and signed credited RAO in
Q96.32 bits. The view projects to the queried block without writing. Raw
`FlowNet`, `FlowUnmatured` and `FlowPosition(netuid, coldkey)` store net,
aggregate and individual values at their last touch. A missing net has zero
values. Check subnet existence separately.

## Emission gate

Release 508 divides each eligible subnet's moving price by the sum of moving
prices. It sorts those shares from largest to smallest. With the flow gate off,
each subnet receives the gate multiplier for its own share. With it on, **only
the order of subnets receiving those multipliers changes**.

* `EmissionBarRank` sets the one-based midpoint K (default 32). The bar
  `EmissionGateBar` is the Kth largest positive price share, or the smallest
  positive share if there are fewer than K. With K set to zero, the bar is the
  share where cumulative descending price shares reach `EmissionBarQuantile`
  (default 0.61).
* The pallet recomputes the bar when unset and on blocks divisible by 360.
  It stores only positive results. Root can change K or the quantile through
  `AdminUtils.sudo_set_emission_bar_rank` or
  `AdminUtils.sudo_set_emission_bar_quantile`. Either clears the bar.
  `AdminUtils.sudo_set_emission_gate_exponent` controls the steepness
  `EmissionGateExponent` (h, default 3) without clearing it.
* For the price share s at a given rank the Hill multiplier is
  `1 / (1 + (bar / s)^h)`. At refresh, rank K passes half. Larger shares
  pass more and smaller shares, including a strictly smaller K+1, pass less,
  approaching zero gradually. Equal prices have equal multipliers. This is a
  soft step. Between refreshes the midpoint can move in rank as prices change.

After activation, order subnets with positive price shares by descending signed
credited flow `FlowNet - FlowUnmatured` projected to this block (signed i128
Q96.32 bits). Break ties by ascending netuid, even if all flows are zero or
negative. Release 508 sorts values alone and has no explicit subnet tie-break.
The subnet at flow rank r gets the multiplier of the rth largest price share,
applied to **its own** price share. Flow magnitude never weights payouts.
Zero price shares remain zero.

For example, with prices 4, 2 and 1, K = 2 and h = 3, the multipliers at
refresh are 8/9, 1/2 and 1/9. If flow reverses the order, price 1 receives
8/9 and price 4 receives 1/9. Both modes renormalize the products, then
redistribute disabled subnets' emission as before. A zero bar leaves shares
unchanged, as does fixed-point underflow of every product. Zero total moving
price still gives zero allocation.

## Flow accounting

* A position spans the coldkey's hotkeys on one subnet, matching conviction.
  Transfers move a proportional slice of the purchase mass. Hotkey changes
  leave the position intact. Cross-subnet swaps are an exit and a fresh entry.
  A sale retires the fraction of the seller's live alpha debited, including the
  alpha fee, after any unfilled amount is refunded. Pre-upgrade alpha shares the
  denominator but contributes no initial mass.
* Use actual pool fills excluding fees. Ordinary and basket purchases add equal
  amounts to net and unmatured balances. Basket positions belong to escrow.
  Registration collateral matures. The burned portion and gamma burns count
  immediately. Short sales debit proceeds immediately. Covers mature as
  described below.
  Gamma conversions between pools count both real swap legs. Direct emission
  injections, taxes, fee conversions and simulated trades add nothing.

## Monthly decay and maturity

Root sets `FlowDecayRate` with `AdminUtils.sudo_set_flow_decay_rate(blocks)`
(call 141). The value is **1/μ in blocks**, defaults to 216,000 (30 days at
12 seconds per block), and must be positive. The call emits
`FlowDecayRateSet { blocks }`. One parameter keeps the forgetting and liquid
maturity time constants equal when root tunes them. It does not set either
conviction rate.

For an elapsed interval of x time constants, let d = exp(−x).

* The signed net N and **all** unmatured mass U forget history by the same
  factor d. Net is rounded toward zero to whole RAO on projection or update.
  An immediate outflow of 1,000,000 RAO alone leaves N = −367,879 after
  one period. No new purchases are required for negative flow to recover.
* Liquid U also matures by d. A purchase of amount A initially has N = U = A.
  Without other activity, N ≈ A d, U ≈ A d² and credited flow R ≈ A d (1 − d).
  After 30 days at the default rate those are about 36.79%, 13.53% and
  23.25% of A. A later sale debits full current proceeds, so selling after a
  long hold can leave negative flow even at an unchanged price.
* Locking adds **zero** upfront flow credit. A purchase of 1,000 RAO starts
  at zero credited flow and has about 232 RAO of credit after one period,
  whether the resulting alpha is unlocked, locked for conviction or locked
  perpetually. There is no longer an upfront term discount, held tranche or
  pause in maturity. Actual conviction and stake availability remain separate.

### Short covers

Mint and Lift openings debit their actual sale proceeds immediately.
`Lending.ShortFlowOpened` records the flow clock per subnet and holder,
follows a coldkey swap and is deleted at retirement. A short that predates
flow collection has no matching debit and earns no cover credit.

A successful buy-back, including a fee-free default, adds pending mass to
`FlowUnmatured`. Eligibility is the smaller of the actual fill excluding fees
and the opening proceeds remaining after decay. This cap is necessary because
a later or more expensive buy-back could otherwise outweigh the original
debit. Lifted principal, refunds and unspent custody are excluded. The alpha
is burned or returned to the pool, so the pending mass belongs to the subnet
and cannot be retired by a holder's stake sale.

The cover uses the same forgetting and maturity factors as a purchase.
Only matured cover flow enters N. At close N is unchanged by the fill and
R falls by the pending amount. For an isolated short with remaining debit B,
eligible cover C ≤ B and d measured since close, ignoring whole-RAO rounding,

* U = C d²
* N = −B d + C d (1 − d)
* R = N − U = (C − B) d − 2 C d² ≤ 0

This prevents a positive round trip even if the opening debit has aged.
Neither the short open-interest cap nor collateral requirements change.

The runtime integrates elapsed blocks divided by the applicable rate. A rate
change checkpoints the block and elapsed periods in `FlowDecayCheckpoint`,
so prior time keeps its old rate without scanning subnets or accounts.
`FlowNetLast` records the clock at each subnet's last net and pending cover
update. Aggregate and individual purchase mass store their own clock in
Q64.64 periods. These timestamps
replace raw block numbers in the pre-release flow format. Release 508 has
no credited-flow history to convert. Reads project without writing, including
the RPC and the emission gate. Only updates persist the projected balances.

## Existing conviction locks

`UnlockRate` controls exponential loss of locked mass. `MaturityRate` controls
conviction growth and decay. Both defaults change from 934,866 to 216,000
blocks. The one-time `conviction_rates_30_days` migration sets both live
storage values, including explicit overrides. It leaves lock records intact.

The existing lock projection uses the current rates for the entire interval
since each record's last update, including time before the upgrade. A decaying
lock untouched for 30 days therefore goes from about 79.37% remaining under
the old rate to 36.79% under the new rate, even on the first post-upgrade
read. Its half-life falls from about 90 days to 20.79 days. Individual and
aggregate records can have different last updates. Perpetual locks retain
their principal. A non-owner perpetual lock starting at zero conviction
reaches about 63.21% after one month. Owner locks still receive immediate
conviction. The minimum subnet age for ownership changes is unchanged.
