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
net RAO, unmatured RAO in unsigned Q64.64 bits and signed credited RAO in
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
  Transfers move a proportional slice of each maturity bucket. Hotkey changes
  leave the position intact. Cross-subnet swaps are an exit and a fresh entry.
  A sale retires the fraction of the seller's live alpha debited, including the
  alpha fee, after any unfilled amount is refunded. Pre-upgrade alpha shares the
  denominator but contributes no initial mass.
* Use actual pool fills excluding fees. Ordinary and basket purchases add equal
  amounts to net and unmatured balances. Basket positions belong to escrow.
  Registration collateral matures, while the burned portion, gamma burns and
  short covers count immediately. Short sales debit proceeds immediately.
  Gamma conversions between pools count both real swap legs. Direct emission
  injections, taxes, fee conversions and simulated trades add nothing.
* Seven days means 50,400 twelve-second blocks. Liquid balances decay
  exponentially. Release 508 unlocks continuously. For flow only, use the
  configured unlock time constant at lock entry as a fixed term, equal to the
  area under its remaining locked fraction curve. Round expiry up to a chain day
  to bound the number of expiry buckets. Perpetual locks get full credit.
  Locking discounts the proportional liquid balance immediately and freezes that
  discounted amount until expiry. Then liquid decay resumes. Changes in lock
  settings affect subsequent locks. No withdrawal restriction changes.
