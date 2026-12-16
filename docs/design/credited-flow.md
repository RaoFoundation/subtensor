---
title: "Release 509 credited flow"
description: "Collection, maturity, query encoding and the proposed root cutover for subnet emissions."
---

# Credited flow

The first upgrade records the block in `FlowStartBlock`, initializes every live
non-root subnet at zero and sets `FlowGateEnabled` to false. No previous trades
or positions are imported. Registration initializes the same counters. Dissolution
removes totals and the metered cleanup clears positions before reuse. Re-running
the upgrade leaves history and activation unchanged.

Only a root dispatch of `AdminUtils.sudo_enable_flow_gate` enables the gate.
It invalidates the price bar once, preserving all flow history. The next emission
calculation establishes a flow bar. There is no timer or automatic activation.

## Reading a subnet

`SubnetInfoRuntimeApi_get_credited_flow` and JSON-RPC
`subnetInfo_getCreditedFlow(netuid, at?)` return the SCALE tuple
`(Option<u64>, bool, i128, u128, i128)`. Fields are start block, enabled flag,
net RAO, unmatured RAO in unsigned Q64.64 bits and signed credited RAO in
Q96.32 bits. The view projects to the queried block without writing. Raw
`FlowNet`, `FlowUnmatured` and `FlowPosition(netuid, coldkey)` store net,
aggregate and individual values at their last touch. A missing net has zero
values. Check subnet existence separately.

## Decisions for Jacob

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
* Use signed net minus unmatured flow. Translate by subtracting the lesser of
  zero and the minimum eligible score before normalization. This preserves
  signed order and ties. The worst negative gets zero. An extreme negative can
  compress differences among the others. The existing positive-share rank or
  quantile, Hill exponent and 360-block cadence apply to normalized demand.
  Ties get the same gate factor. Multiply moving-price shares by that factor
  and normalize again. Existing emission eligibility and disabled-subnet
  redistribution still apply.
* At an all-zero launch, an equal negative distribution or a zero gated total,
  use ungated moving-price shares. If moving prices themselves sum to zero,
  retain the existing zero allocation. Enable is one-way in this proposal.
