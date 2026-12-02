---
title: "Longs (team TAO raise): spec"
description: "Normative specification of the longs of the lending pallet: the lift, the alpha collateral valued at its sale value, the lift cap, interest paid by a sale of collateral, default, expiry and deregistration settlement."
---

# Longs (team TAO raise): spec

Status: design decided by Jacob on 2026-12-02 UTC. This is a companion to `SPEC-v2.3.md` (shorts). Longs ship in the same runtime upgrade as shorts (scope change of 2026-12-02 12:58 UTC). Each side has its own sudo switch, and both switches start off. Longs change one thing in v2.3: neither side has a top-up (design change of 2026-12-02 14:14 UTC).

All times are in blocks (12 s each, 7,200 a day). All amounts are in rao (1 TAO = 10^9 rao). "Sudo" means a root-origin call.

## 1. What a long is

A long lets an account raise TAO from a subnet's pool without lowering the price. The intended use is a subnet team raising capital from its own pool. Anyone may open.

* At open the holder locks alpha collateral `A`, taken from their stake. `A` is fixed at open: there is no top-up and no withdrawal.
* The chain **lifts** `L` TAO and a matching amount of alpha `α_lift` out of the pool, so the price does not move and the pool gets thinner. `α_lift` is held on the pallet's books.
* The holder receives `L` TAO in their free balance, to withdraw or use.
* The long pays interest on `L`. The interest is due in TAO. The chain sells a part of `A` into the pool for it and burns the TAO the sale pays.
* The long ends in one of four ways:
  * **close**: the holder repays `L`; accrued interest is paid from `A`; the pool gets back exactly what was lifted; the rest of `A` is returned;
  * **expiry**: the time limit hits, and the long defaults;
  * **default**: `A` cannot pay an interest charge, or expiry is reached;
  * **deregistration**: the subnet is dissolved.

A long cannot push its own subnet toward deregistration: the lift does not move the price that ranking uses.

Notation:

| Symbol | Meaning |
|---|---|
| `L` | TAO lifted from the pool and paid to the holder |
| `α_lift` | alpha lifted with `L`, `⌊L × R / T⌋` at open |
| `A` | alpha collateral, locked from the holder's stake; it only falls, by the alpha sold for interest |
| `sale(a)` | TAO a simulated sale of `a` alpha into the current pool would pay (normal swap, fees included), rounded down |
| `spot` | the subnet's current pool price |
| `T` | live pool TAO of the subnet (`SubnetTAO`) |
| `R` | live pool alpha of the subnet (`SubnetAlphaIn`) |
| `M` | cover multiple, `cover_bps / 10,000` |
| `D` | amount due on default or deregistration: `L` plus unpaid interest |

## 2. Prices

There is **no new price average**. Longs use two existing prices, plus one simulated swap:

* **`sale(A)`**, the actual swap output of selling `A` into the current pool, after price impact and fees, rounded down, for cover, utilisation, the size of an interest sale and default sizing. At open, `sale(A)` is measured against the pool **after** the lift, with `L` TAO and the lifted alpha already removed. At later checks it is measured against the live pool with the lift still out.
* **`spot`**, the subnet pool's current price, used inside that swap and as the pool ratio `T / R`.
* **`SubnetMovingPrice`**, mainnet's existing moving price, only for the deregistration settlement price (section 10).

Deregistration ranking is unchanged: `get_network_to_prune` stays exactly as on mainnet `main`. The diff to pallet-subtensor's prune logic must be zero. Emission keeps its own prices. A lift removes TAO and alpha in proportion, so it does not move the price the ranking uses.

## 3. Who can open, and how much

`open_long(netuid, lifted_tao, collateral_alpha, hotkey)` checks, in this order:

1. `IsLongingEnabled` is true. Otherwise `LongingDisabled`.
2. The subnet is not being dissolved. Otherwise `DissolutionInProgress`.
3. The subnet is in the emission set, meaning the coinbase emits to it now (`get_subnets_to_emit_to`). Otherwise `SubnetNotInEmission`.
4. The caller has no open long on this subnet. One long per coldkey per subnet; otherwise `PositionExists`. The caller is also within the per-holder position limit (shared with shorts); otherwise `TooManyPositions`. A short on the same subnet does not block a long.
5. `L > 0` and the lift leaves `T_after > 0` and `R_after > 0`. Otherwise `InvalidAmount`.
6. **Minimum size:** `L ≥ min_notional`, default **10 TAO** (the same parameter as shorts). Otherwise `BelowMinNotional`.
7. **Lift cap** (section 5). Otherwise `LongInterestCapExceeded`.
8. **Cover** (section 4). Otherwise `CoverageNotMet`.
9. The caller has at least `A` staked on `hotkey` on this subnet, free to leave: stake that a conviction lock or a miner collateral holds does not count. Otherwise `InsufficientStake`.

Then the chain takes `A` out of the named hotkey's stake onto the position's books, lifts `L` TAO and `α_lift = ⌊L × R / T⌋` from the pool (price unchanged except for at most a 1-rao rounding effect), pays `L` to the holder's free balance, records the position and schedules its first interest charge (section 7). Event: `LongOpened { who, netuid, lifted_tao, lifted_alpha, collateral }`.

There is no minimum pool size, no deposit, no increase and no age gate. The open pays no TAO in: a long has no interest balance. When longing is switched off, only new opens stop. Close, interest, default, expiry and deregistration settlement all keep working.

## 4. Cover

Each position must satisfy, at open:

`sale(A) ≥ M × L` with `M = 4` (`cover_bps = 40,000`).

* `sale(A)` is rounded down. `M × L` is rounded up.
* `sale(A)` is the simulated sale into the pool **after** the lift (with `L` TAO and `α_lift` already removed), fees included.
* The check uses the position's own numbers only. There is no whole-book rule.
* Cover is checked only at open. `A` is fixed at open and is not rechecked.

Why sale value, not `A × spot`, is in section 13.

## 5. Lift cap

Each subnet keeps a running sum `LongLiftTotal[netuid]`, equal to Σ `L` over all its open longs. A new open is refused if

`LongLiftTotal + L_new > max_long_share_bps / 10,000 × T_after`

* `L_new` is this open's lifted TAO.
* `T_after` is the **live** pool TAO after this open's own lift.
* The default for `max_long_share_bps` is **100 (1%)**. It is sudo-settable (section 14).

The sum uses stored `L`, not current value, so it does not creep as the price moves. It changes by exactly the change in a position's stored `L`:

* `+L` on open;
* `−L` on close, expiry, default and deregistration settlement.

The entry is removed when the subnet's lending record is dropped.

**Math (50/50 constant-product pool).** Lifting `L` TAO and matching alpha leaves the price unchanged. `T_after = T0 − ΣL` and the cap is `ΣL ≤ s × (T0 − ΣL)`, that is `ΣL ≤ T0 × s / (1 + s)`:

| `s` | `ΣL` at most | Pool TAO after | Price at open |
|---|---|---|---|
| 1% (default) | `T0 / 101` | `0.990 T0` | unchanged |
| 50% | `T0 / 3` | `2/3 T0` | unchanged |

The pool is thinner, so a later trade of a given size moves the price more. A same-block add of TAO to the pool can make the live `T` briefly larger and so enlarge one long slightly. That is accepted.

The cap is shared by every long on the subnet. One long can fill it and keep others out. There is no rule against this: at launch settings 1% is the size of the experiment, and the cap is raised by sudo as longs prove themselves. Lowering the cap below the live sum does not close open longs; it only refuses new opens.

## 6. No top-up, and close

* **There is no top-up and no withdrawal**, for longs and for shorts (design change of 2026-12-02 14:14 UTC). A position is opened, and then it is closed in full, expires, defaults or is settled at deregistration. `A` is fixed at open. After that `A` only falls, by the alpha sold for interest.
* **Close** `close_long(netuid)` closes the **whole** position. There is no partial close. Steps:
  1. Settle accrued interest from `A` (section 7): the chain sells the alpha that pays it and burns the TAO. Refuse with `CloseInsolvent` if all of `A` cannot pay it, or if the pool does not take the sale. A refused close changes nothing. If `A` cannot pay, the next scheduled charge defaults that long.
  2. Take exactly `L` TAO from the holder's free balance. The holder's account stays alive. Refuse with `InsufficientBalance` if they cannot pay it.
  3. Put **exactly** `L` TAO and **exactly** `α_lift` back into the pool. The price may move. The move is bounded by the lift cap (at the 1% launch cap, even a price that halves during the loan moves the close price by about half a percent). No alpha is burned or created.
  4. Return what is left of `A` to the holder's stake on the original hotkey. Remove the position, its interest schedule and its expiry entry, and lower `LongLiftTotal` by `L`.
  Event: `LongClosed { who, netuid, lifted_tao, lifted_alpha, interest_burned, collateral_returned }`.

## 7. Interest

The rate formula is the same as shorts in `SPEC-v2.3.md` section 7. Only utilisation and the payment source differ.

**Base rate.**

`base = min(max(apr, y + m), cap)`

with `apr` = **20%**, `m` = `yield_margin_bps` = **5 percentage points**, `cap` = **200%**.

`y` is the subnet's own recent staker yield, per year, in bps, computed exactly as in v2.3 section 7:

`y = ⌊v × 2,628,000 × 10,000 / A_out⌋`, where `v = ⌊E × V − min(E × R_root, E × V)⌋`

* `E` = `SubnetAlphaOutEmission[netuid]`, the alpha the last block emitted outside the pool.
* `V` = the validator emission share (`get_float_subnet_validator_emission_cut`).
* `R_root` = root's share (`get_root_emission_share`).
* `A_out` = `SubnetAlphaOut[netuid]`, the alpha outside the pool.
* `y = 0` when `A_out = 0` or the subnet is not in the emission set now. `y` saturates at `u32::MAX`.

The parameters `apr_bps`, `yield_margin_bps`, `rate_cap_bps`, `rate_delay_blocks` and `charge_interval_blocks` are the same store as shorts.

**Rate.** With utilisation `u = L / sale(A)`, on the `A` the position holds now:

`rate = min(cap, base × max(1, u))`

`sale(A)` is measured on the live pool with the lift still out. If `sale(A) = 0`, `u` is treated as above the cap and `rate = cap`. The rate is linear above `u = 1` and has no exponent parameter. The rate is not scaled by how full the lift cap is.

At a 4× open, `u ≤ 1/4` and the rate stays at `base` until `sale(A)` falls to `L`. After that it rises toward the cap as the loan gets close to underwater.

**Accrual.**

* Interest accrues per block on `L`. It is due in TAO: `L × rate / (10,000 × 2,628,000)` for each block.
* The base rate and the cap of every block count in full. Each subnet with open positions keeps running sums of them in its debt index (the index of v2.3 section 7), stepped once per block per subnet. No long is visited per block.
* The utilisation `u` is read when a position accrues: at a scheduled charge, a close, an expiry and a deregistration settlement. It applies to the blocks since the position's previous accrual. `sale(A)` is a swap simulation of one position's collateral; the chain runs it once per accrual, not once per long per block.
* With `u ≤ 1`, the usual case, the amount is the sum of the per-block amounts at the base rate, to the rao.

**Charge.**

* Interest is **charged** every `charge_interval_blocks`, default **1,800 (4 times a day)**.
* Each position has its own grid of due blocks: `opened_at + n × charge_interval_blocks`. Charges are therefore spread over blocks and do not all fire on one boundary.
* A per-block due index is drained in `on_initialize` with the **shared** shorts work budget (`MaxChargesPerBlock`). Anything left over is carried to the next block.
* A charge that runs late rejoins its grid at the next grid block.
* A close, an expiry and a deregistration settlement also settle the accrued interest first, the same way.

**Payment: a sale of collateral.** The interest of a long is paid from `A` (design change of 2026-12-02 14:14 UTC, corrected at 14:17 UTC). There is no TAO interest balance.

1. `due` is the interest accrued since the previous accrual, in TAO.
2. The chain takes from `A` the least alpha whose sale into the live pool pays at least `due`. The sale is the normal swap, fees included, with no price bound. The alpha is rounded up.
3. The chain **sells** that alpha into the pool through the normal swap path. The alpha goes into the pool as in any sale, and the price moves as in any sale. The alpha is not burned.
4. The chain **burns** the TAO the sale paid. It leaves total issuance, and no pool and no account is credited, the same as short interest.
5. If all of `A` sells for less than `due`, the chain sells all of `A`, burns what the sale paid, and the rest of `due` is **unpaid interest**.

The TAO burned is the TAO the sale paid. It is at least `due`, and above it only by the rounding of the alpha. Event: `LongInterestCharged { who, netuid, burned, alpha_sold, rate_bps }`.

**Sizing a sale.** "The least alpha whose sale pays an amount" is found against the swap's own simulation. The search starts at the pool invariant's own answer and corrects it with at most 6 simulations. If that does not reach the amount, a bisection of `A` with 10 simulations does; its result pays the amount and is above the least such alpha by at most `A / 2^10`. The same search sizes the collateral a default keeps (section 8). The weights count both limits.

**A charge the collateral cannot pay is a default.** If all of `A` sells for less than the interest due at a scheduled charge, the long defaults (section 8) with the remainder as unpaid interest. At a 4× open this takes a fall of the sale value of `A` to less than the interest of one charge interval.

**A sale the pool does not take is not a default.** The swap can refuse a sale that its own simulation priced. One case: the swap fee of a small sale is below the existential deposit and the block author has no account to receive it. Then nothing is sold and nothing is burned. `A` could have paid, so the long does not default:

* at a scheduled charge, the interest stays accrued and the next charge settles those blocks too;
* a close is refused with `CloseInsolvent` and changes nothing;
* an expiry counts that interest as unpaid interest in `D` (section 8), so the pool keeps collateral for it.

**Rate tightening delay.** A sudo change that raises `apr_bps`, `yield_margin_bps` or `rate_cap_bps`, or lowers `rate_delay_blocks`, waits `rate_delay_blocks`, default **21,600 (3 days)**, exactly as for shorts. It is stored as `PendingLendingParams` and applies at its block. A loosening applies at once. Changes in `y` or `u` are not parameter changes and apply at the next accrual.

## 8. Default

A long defaults in two cases: a scheduled charge that `A` cannot pay, or expiry (section 9). There is **no forced close** mid-life, and cover is not rechecked after open. Then:

1. Accrued interest is settled from `A` (section 7): collateral is sold and the TAO is burned. If `A` cannot pay it, all of `A` is sold and the rest is unpaid interest. If the pool does not take the sale at an expiry, all of that interest is unpaid. `D = L + unpaid interest`.
2. `sale(A)` of the collateral that is left is measured on the live pool with the lift still out, rounded down.
3. If `sale(A) ≥ D`, the chain keeps the least `a* ≤ A` such that a simulated sale of `a*` would pay at least `D`. `a*` is rounded up, in favour of the pool. The rest `A − a*` is returned to the holder's stake on the original hotkey.
4. If `sale(A) < D`, the pool keeps all of `A` and the stakers take the gap `D − sale(A)`. The holder is refunded no alpha.
5. `α_lift` and the kept alpha (`a*` or all of `A`) are deposited into the pool. `L` is not returned. The kept alpha goes into the pool in place of the missing TAO. The price will fall; that is the default.
6. The position, its schedule and its expiry entry are removed, and `LongLiftTotal` falls by `L`.

A default after a charge that `A` could not pay has no collateral left: nothing is kept and nothing is refunded, and the stakers take the gap `D`.

Nothing in a default can fail. If the original hotkey no longer exists when collateral is refunded, the chain creates it for the holder when its hotkey rules allow, so the stake stays within the holder's reach.

Event: `LongDefaulted { who, netuid, lifted_tao, lifted_alpha, alpha_kept, alpha_refunded, unpaid_interest, tao_burned }`. Defaults can be front-run. That is accepted: MEV shield covers it and defaults are rare.

For stakers to lose TAO, `sale(A)` has to fall below `D` within the loan's lifetime (more than about 75% from the 4× open check, plus unpaid interest), and the 1% cap bounds how large that loss can be.

## 9. Maximum duration and expiry

A long expires at `opened_at + max_long_duration_blocks`. The default duration is **50,400 (7 days)**, with bounds 7,200 to 2,628,000. This is a launch hyperparameter, sudo-settable, and is a separate store from the short duration.

* Expiry uses the **current** parameter value. Raising it extends open longs, and lowering it makes older longs overdue at once.
* At expiry the chain **defaults** the long (section 8). It does not try to pull `L` from the holder's free balance. Holders who want to repay must close themselves before expiry.
* If the expiry block is also a charge block, the expiry runs first. It settles the accrued interest once, as in section 8, and ends the long, so that block's charge finds nothing to do.
* Expiries run in `on_initialize`, oldest `opened_at` first, using an index ordered by `opened_at`. Because every long uses the same duration, that order is also the order of expiry.
* They share the shorts per-block expiry budget, and the rest carries over. A sudo cut that makes thousands of positions overdue is processed over many blocks and never overruns block weight.
* Longs on a subnet being dissolved are skipped. The dissolution settles them.

Event: `LongExpired { who, netuid, lifted_tao, lifted_alpha, alpha_kept, alpha_refunded, unpaid_interest, tao_burned }`. People can time trades around a known expiry block. That is accepted.

## 10. Deregistration settlement

When a subnet is dissolved, every open long on it is settled in the **same** infallible settlement walk as shorts (v2.3 section 10), batched at `settlement_batch_size` (64 per step) with metered weight, resuming across blocks. The walk settles the subnet's shorts first, then its longs.

* `S_dereg` is the subnet's `SubnetMovingPrice` (the same price mainnet uses to rank and pick the subnet for deregistration), read **once** at the first settlement step and frozen in the settlement record. Shorts and longs on the same subnet share that frozen price.
* The collateral is worth `A × S_dereg`, rounded down. That worth is paid once from the dissolution pot. `A` is not also paid as ordinary stake.
* **Interest at the settlement price, not by a sale.** Interest accrued up to the first settlement step is settled first. The pool is being dissolved, so no collateral is sold into it. The chain values the collateral at `S_dereg` instead: it burns `min(due, A × S_dereg)` TAO out of the pot, and the alpha that amount stands for (`⌈burned / S_dereg⌉`) leaves `A` and is retired with the subnet. The rest of `due` is unpaid interest. The rate of the last blocks reads `sale(A)` on the pool as the walk found it; the walk does not change the pool.
* `V` is the worth of the collateral that is left: `A × S_dereg` less the interest burned.
* `min(D, V)` goes to the subnet's stakers' pot, where `D = L + unpaid interest`. This is the stakers being repaid the TAO that was lifted, up to the collateral's value.
* The rest of `V` (`V − min(D, V)`) goes to the holder. If `V < D`, the holder gets no collateral payout and the stakers take the gap.
* No new TAO is minted. Everything is paid from the dissolution pot. If the pot holds less than the worth of the longs' collateral, the longs are paid in the order of the walk up to what the pot holds; `V` of a long is never more than the pot still holds. Settlement uses the same infallible balance operations as shorts: saturating math, existence not required, no keep-alive or existential-deposit failure path, and the amount moved is the amount read. There is no retry queue and no forced-settlement call.
* The pot (`SubnetTAO`) is lowered once, when the walk ends, by everything the longs took out of it: the interest burned, the stakers' part and the holders' part. The stakers' part is paid to the stakers on top of their share of the pot that is left.
* `α_lift` is retired with the subnet and pays nothing.
* `LongLiftTotal` falls by `L`.

Events: `LongInterestCharged` for the interest, with `alpha_sold` the alpha that interest stands for at `S_dereg`; then `LongSettledOnDissolution { who, netuid, price, paid, refund }`.

## 11. Issuance and accounting

* A long does not mint or burn alpha, and it does not mint TAO. Alpha issuance is unchanged by open, charge, close or default. The lift moves existing pool alpha out of the pool's reserve; an interest sale, a close and a default move alpha into it. At deregistration the subnet's alpha is retired as it is today, including `α_lift` and `A`.
* `L` paid to the holder at open is existing pool TAO, not new TAO. On a successful close, that amount returns to the pool from the holder's free balance.
* Interest is burned and leaves total issuance: the TAO a sale of collateral paid, or at deregistration the TAO taken from the pot. The pool pays that TAO and gets the sold alpha, as in any sale. The swap's fee on the sale is handled as for any sale.
* The alpha a long locks (`A` and `α_lift`) is held on the pallet's books, in the position's record. It is counted in the alpha outside the pool (`SubnetAlphaOut`), it is no account's stake, and it earns nothing. A long locks no TAO, so it has no custody account. `L` is not kept by the chain after open.
* Coldkey swap moves a holder's positions to the new coldkey atomically.
* Ranking and emission are unchanged from `main`.

## 12. Interaction with shorts

A long and a short may both be open on the same subnet, including by the same coldkey (one of each).

A matched long and short can thin a pool: the long lifts TAO and alpha, and the short sells minted alpha into the thinner pool. Both sides pay interest, so the pair is not free. That is accepted. The lift cap and the short open-interest cap each still apply on their own side.

Work budgets (`max_charges_per_block`, `max_expiries_per_block`, `settlement_batch_size`) are shared. Charges, expiries and dissolution steps for longs drain the same per-block budgets as shorts.

The short rate is not scaled by how full either cap is (v2.3 decision, 2026-12-02 UTC). The long rate is not scaled that way either.

## 13. Attack reasoning

The main use of a long is a team taking TAO out of its pool without lowering the price. That puts stakers at risk if the team can do it without putting enough of its own alpha at risk.

**Why default cannot profit the team.** At open, `sale(A) ≥ 4L`. The team could have sold that same `A` into the pool for at least `4L`. Instead it takes only `L`. If it later defaults, the pool keeps just enough of `A`, valued at that moment's sale value, to cover `L` plus unpaid interest, and the rest is refunded. Even if the team dumps other alpha after open and crashes the price, it has ended up with `L` and a refund of leftover collateral (less the collateral sold for interest), which together are worth less than the `4L` it could have taken by selling `A` at open. A default cannot beat a plain sale of the collateral.

**Why interest cannot be skipped.** Interest is taken from `A` by the chain. The holder has no balance to leave empty, so a long cannot run without paying.

**Why sale value, not spot.** Valuing `A` at `A × spot` would count a pile of alpha at a price that selling it could never realise, because the sale would crash a thin pool. A team could post that pile, take `L`, walk away, and leave stakers with alpha worth far less than the TAO that left. `sale(A)` is the real swap output after price impact, so the 4× check is in TAO the pool could actually have paid.

**Why 4×, and why no forced close.** The 4× sale-value cover is the cushion. Interest rises as `sale(A)` falls toward `L`, which pushes the team to repay. For stakers to take a gap, sale value has to fall more than 75% within the loan's life, and only the capped `L` (1% of live pool TAO at launch) is at risk. That is the same choice as shorts: no mid-life liquidation.

## 14. Parameters

All parameters are sudo-settable. Interest-rate parameters, `min_notional` and the work budgets are the v2.3 stores, shared with shorts. The enable flag, cover, cap and duration are long-specific. All numbers are launch hyperparameters.

| Parameter | Default | Bounds | Setter |
|---|---|---|---|
| `IsLongingEnabled` | false at launch | bool | `set_is_longing_enabled` |
| `cover_bps` (M), long | 40,000 (4×) | 10,000 – 100,000 | `set_long_params` |
| `max_long_share_bps` | 100 (1% of live pool TAO) | 1 – 10,000 | `set_long_params` |
| `max_long_duration_blocks` | 50,400 (7 days) | 7,200 – 2,628,000 | `set_long_params` |
| `min_notional` | 10 TAO (shared with shorts) | 0.1 – 10,000 TAO | `set_lending_params` |
| `apr_bps` | 2,000 (20%), shared | 1 – 10,000 | `set_lending_params` (a raise waits the delay) |
| `yield_margin_bps` (m) | 500 (5 pts), shared | 0 – 10,000 | `set_lending_params` (a raise waits the delay) |
| `rate_cap_bps` | 20,000 (200%), shared | `apr_bps` – 1,000,000 | `set_lending_params` (a raise waits the delay) |
| `rate_delay_blocks` | 21,600 (3 days), shared | 0 – 216,000 | `set_lending_params` (a cut waits the delay) |
| `charge_interval_blocks` | 1,800, shared | 1 – 7,200 | `set_lending_params` |
| `max_charges_per_block` | shared with shorts | 1 – hard max | `set_work_budgets` |
| `max_expiries_per_block` | shared with shorts | 1 – hard max | `set_work_budgets` |
| `settlement_batch_size` | 64, shared with shorts | 1 – hard max | `set_work_budgets` |

The per-block work budgets are sudo-settable, but each is clamped to a hard maximum (a runtime constant) that the benchmarks show keeps the block within its weight limit.

Changing a default never rewrites a live chain's stored parameters. A fresh initialisation (the longs upgrade) writes these defaults. `IsLongingEnabled` starts false. Sudo switches it on.

## 15. Extrinsics, events, errors, storage

**Calls** (pallet-lending, in addition to v2.3):

* user calls: `open_long`, `close_long`;
* root calls: `set_is_longing_enabled`, `set_long_params`.

`set_lending_params` and `set_work_budgets` already exist for shorts and also apply here. There is no top-up call for either side.

Runtime API views: `long_params`, `market(netuid)` also reports `LongLiftTotal`, long cap room and the long base rate, `long_position`, `longs_of`, `quote_open_long`, `quote_close_long`.

**Events:**

* switch and parameters: `IsLongingEnabledSet`, `LongParamsSet`;
* positions: `LongOpened`, `LongClosed`, `LongInterestCharged`, `LongDefaulted`, `LongExpired`, `LongSettledOnDissolution`, `PositionRekeyed` (coldkey swap, shared).

**Errors:**

* `LongingDisabled`, `DissolutionInProgress`, `SubnetNotInEmission`;
* `PositionExists`, `TooManyPositions`, `NoPosition`;
* `InvalidAmount`, `BelowMinNotional`, `LongInterestCapExceeded`, `CoverageNotMet`;
* `InsufficientStake`, `InsufficientBalance`, `CloseInsolvent`, `InvalidParams`, `Overflow`.

**Storage** (pallet-lending, in addition to v2.3):

* `IsLongingEnabled`;
* `LongParamsStore`;
* `LongPositions` (holder, netuid) → \{`L`, `α_lift`, `A`, `hotkey`, `opened_at`, accrual, `charge_at`\};
* `LongLiftTotal[netuid]`;
* longs share `HolderPositions`, `TotalPositions`, the debt index `DebtIndexes` (which also carries the rate sums of the longs), the interest index `Due` / `NextDue`, the expiry index (ordered by `opened_at`), and `DissolvingSubnets` with the settlement record \{frozen `S_dereg`, cursor\}.

## 16. Invariants

Each of these is checked in try-state and in tests.

1. Σ `L` over a subnet's open longs = `LongLiftTotal[netuid]`.
2. Each long's record holds exactly that position's `A` and `α_lift`. The alpha the longs of a subnet hold is outside the pool: Σ `A` + Σ `α_lift` ≤ `SubnetAlphaOut`. A long locks no TAO.
3. Every open ends with `sale(A) ≥ M × L` for that position, with `sale(A)` measured on the pool after the lift (with `L` TAO and `α_lift` already removed).
4. Every open ends with `LongLiftTotal ≤ max_long_share_bps × T / 10,000`, measured right after the open.
5. A long never mints or burns alpha, and never mints TAO. Alpha issuance does not change at open, charge, close or default.
6. Interest charged = TAO burned = the TAO the sale of collateral paid. The pool's TAO falls by it and the pool's alpha rises by the alpha sold. No charged interest reaches any account.
7. After a scheduled charge, no open long has unpaid interest; such a position has defaulted. `A` only falls, and only by the alpha sold for interest.
8. `apr ≤ base ≤ rate ≤ cap` at every accrual.
9. No open long is older than `max_long_duration_blocks` plus the expiry backlog. The backlog is bounded by the shared per-block budget.
10. A dissolution settles each of its longs exactly once, at the frozen `S_dereg`, with `paid + refund = V`, and never fails.
11. Parameters are within bounds, live and pending. A tightening is never applied before its block.
12. Deregistration ranking is identical to mainnet's. Opening a long does not move the spot price or the moving price. An interest charge is a small sale of collateral, which moves the spot price as any sale does. Lending never writes the moving price that the ranking reads.
13. A successful close returns exactly the stored `L` and exactly the stored `α_lift` to the pool, and returns to the holder all of `A` that interest did not sell.

## 17. Not in this spec

Not included: forced close or liquidation, partial close, increase, top-up of either side, withdrawal of `A` mid-life, a TAO interest balance, interest credited to the pool or to any account, interest burned as alpha, valuing collateral at spot, putting the lift back at today's price (no burning or creating alpha on close), scaling the long or short rate with cap fill, minting TAO, a new price average, mint floors, mint gates, a deposit, a minimum pool size, an EMA or other extra threshold, and any other change to v2.3 shorts.

## 18. Decisions (Jacob, 2026-12-02 UTC)

1. **Purpose.** A long is a team raising TAO from its own pool without lowering the price. Anyone may open.
2. **Mechanism.** Lift `L` TAO and matching alpha out of the pool; the holder receives `L`; price is unchanged and the pool is thinner.
3. **Collateral.** Alpha, valued at sale value, at least 4× `L` at open (`cover_bps` 40,000).
4. **Interest.** Same rate formula as shorts; due in TAO; paid by a sale of collateral through the normal swap; the TAO is burned; a charge the collateral cannot pay is a default; rate raises wait 3 days.
5. **Default.** Mirror the short: the pool keeps just enough of `A`, at sale value, to cover `D`; the rest is refunded; no forced close.
6. **Cap.** 1% of live pool TAO, raised later by sudo. One long can fill it.
7. **Duration.** 7 days, the same launch setting as shorts, sudo-settable on its own.
8. **Deregistration.** Settled at the frozen `SubnetMovingPrice`, stakers repaid first, remainder to the holder, same batched walk as shorts.
9. **Close.** Return exactly what was lifted. The price may move. No burning or creating alpha.
10. **Enable.** Sudo switch, starting false, in the same style as `IsShortingEnabled`.
11. **Eligibility.** Emission-set subnets only, one long per coldkey per subnet, minimum `L` of 10 TAO.
12. **Shipping (2026-12-02 12:58 UTC).** Longs ship in the same runtime upgrade as shorts. Each side has its own sudo switch; both start off at genesis and after the upgrade. This replaces "shorts ship first, longs are a later upgrade".
13. **Cover at open (2026-12-02 14:12 UTC).** `sale(A) ≥ M × L` values `A` on the pool after the lift, not before it. The rates are unchanged: the base rate of a long is `min(max(apr, y + m), cap)`, with no other term.
14. **No top-ups (2026-12-02 14:14 UTC).** Neither side has a top-up: no `add_collateral`, no `add_long_collateral`, no `add_long_interest`. A position is opened, then closed in full, expired, defaulted or settled at deregistration. Collateral is fixed at open.
15. **Interest from the collateral (2026-12-02 14:14 UTC, corrected 14:17 UTC).** There is no TAO interest balance `I`. Each charge takes from `A` the least alpha whose real sale pays the interest due, sells it through the normal swap and burns the TAO received. The alpha is not burned. If `A` cannot pay, all of `A` is sold, the TAO is burned and the long defaults with the rest as unpaid interest. A close, an expiry and a default settle accrued interest the same way first. A deregistration uses the deregistration valuation instead of a live sale.

## 19. Open points for Jacob

These are the places the decisions left a gap. Each line is the simplest choice, already written into the sections above.

1. **`sale(A)` at open** is measured against the pool *after* the lift, with `L` TAO and the lifted alpha already removed. Decided by Jacob on 2026-12-02 14:12 UTC; it overrides the earlier choice of the pool before the lift. It is slightly stricter, because the thinner pool increases price impact. Collateral whose sale covers `M × L` on the pool before the lift, and not on the pool after it, does not open.
2. **No interest balance** (was: no minimum `I` at open). Moot since 2026-12-02 14:14 UTC: there is no `I`. `open_long` takes no `interest_tao`. Interest is paid from `A`, so a long cannot default at its first charge for want of a balance.
3. **Default sizing.** `a*` is computed on the live pool with the lift still out (`sale` rounded down, `a*` rounded up so the simulated sale covers `D`). Then `α_lift` and `a*` are deposited together, and `L` is not returned.
4. **Expiry and a last charge in the same block** (was: charge from `I` first). Moot as a question of `I`. The expiry settles the accrued interest once from `A`, by a sale, and then defaults the long. There is no leftover balance to refund.
5. **Deregistration payment.** The worth `A × S_dereg` is paid once from the dissolution pot (not also as ordinary stake). Interest is taken out of it first, at `S_dereg`, and burned; no collateral is sold into the pool that is being dissolved. The rest, `V`, is split: stakers get `min(D, V)`, the holder gets the rest. Lifted alpha is retired and pays nothing. Unpaid interest in this settlement goes to stakers as part of `D`. No new TAO is minted.
6. **`A` is unstaked from a hotkey the caller names**, and refunds of `A` go back to that same hotkey's stake.
7. **`α_lift = ⌊L × R / T⌋`.** Integer rounding can move the price by at most 1 rao of alpha at open.
8. **Close does not take a slippage bound** (was: interest due must already sit in `I`). The interest sale of a close has no price bound, as for every interest sale. The rest of a close is not a swap: it returns the stored lift amounts and takes `L` from the holder's free balance.
9. **Utilisation is read at each accrual**, not for every block. The base rate and the cap of every block count in full. See section 7.
10. **A close that the collateral cannot pay is refused** (`CloseInsolvent`) and changes nothing. The next scheduled charge defaults that long. A close never defaults a position, as for shorts.
11. **A sale the pool does not take, although `A` can pay, is not a default.** A scheduled charge leaves the interest accrued for the next charge. A close is refused. An expiry counts the interest as unpaid in `D`. See section 7.
12. **Locked or bonded stake is not collateral.** Stake that a conviction lock or a miner collateral holds cannot leave, as for an unstake (`InsufficientStake`).
13. **The lifted alpha and the collateral are on the pallet's books**, counted in the alpha outside the pool. They are no account's stake and earn no emission.
14. **A dissolution pot smaller than the worth of the longs' collateral** pays the longs in the order of the walk, up to what it holds. Nothing fails and nothing is minted.
