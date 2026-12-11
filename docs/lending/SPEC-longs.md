---
title: "Longs (team TAO raise): spec"
description: "Normative specification of the longs of the lending pallet: the lift, the alpha collateral and its dump cover, the lift cap, interest paid by a sale of collateral, default, expiry and deregistration settlement."
---

# Longs (team TAO raise): spec

Status: design decided by Jacob on 2026-12-02 UTC. This is a companion to `SPEC-v2.3.md` (shorts). Longs ship in the same runtime upgrade as shorts (scope change of 2026-12-02 12:58 UTC). Each side has its own sudo switch, and both switches start off. Longs change one thing in v2.3: neither side has a top-up (design change of 2026-12-02 14:14 UTC). The cover of a long counts alpha: the dump cover of section 4 (decision 19). The dissolution settlement of both sides is one call in one block (decision 20). The decisions of 2026-12-03 UTC (decisions 24 to 34 of section 18) are applied in the text. Decision 35 (2026-12-04 UTC) keeps the choices that it names as they are coded. Section 20 specifies the second kind of long, the buying long, and lists every fill-in that awaits Jacob.

All times are in blocks (12 s each, 7,200 a day). All amounts are in rao (1 TAO = 10^9 rao). "Sudo" means a root-origin call.

## 1. What a long is

A long lets an account raise TAO from a subnet's pool without lowering the price. The intended use is a subnet team raising capital from its own pool. Anyone may open.

* At open the holder locks alpha collateral `A`, taken from their stake. `A` is fixed at open: there is no top-up and no withdrawal.
* The chain **lifts** `L` TAO and a matching amount of alpha `α_lift` out of the pool, so the price does not move and the pool gets thinner. `α_lift` is held on the pallet's books.
* The holder receives `L` TAO in their free balance, to withdraw or use.
* The long pays interest on `L`. The interest is due in TAO. The chain sells a part of `A` into the pool for it, with no swap fee, and burns the TAO the sale pays. Interest is never taken from the holder's free balance.
* The long ends in one of four ways:
  * **close**: the holder repays `L`; accrued interest is paid from `A`; the pool gets back exactly what was lifted; the rest of `A` is returned;
  * **expiry**: the time limit hits, and the long defaults;
  * **default**: an interest charge leaves no collateral, or expiry is reached;
  * **deregistration**: the subnet is dissolved.

A long cannot push its own subnet toward deregistration: the lift does not move the price that ranking uses.

Notation:

| Symbol | Meaning |
|---|---|
| `L` | TAO lifted from the pool and paid to the holder |
| `α_lift` | alpha lifted with `L`, `⌊L × R / T⌋` at open |
| `A` | alpha collateral, locked from the holder's stake; it only falls, by the alpha sold for interest |
| `sale(a)` | TAO a simulated sale of `a` alpha into the current pool would pay (the swap's own simulation, with no swap fee), rounded down |
| `spot` | the subnet's current pool price |
| `T` | live pool TAO of the subnet (`SubnetTAO`) |
| `R` | live pool alpha of the subnet (`SubnetAlphaIn`) |
| `l` | the share of the pool TAO a lift takes, `L / T`, with `T` before the lift |
| `w_α`, `w_τ` | the weight of alpha and of TAO in the subnet's pool, `w_α + w_τ = 1`; both are 0.5 on a constant-product pool |
| `X` | the subnet's alpha supply at the open (section 4) |
| `h` | the interest headroom of the cover, in alpha (section 4) |
| `D` | amount due on default or deregistration: `L`. A long carries no unpaid interest |

## 2. Prices

There is **no new price average**, and the cover of a long reads **no price at all**. Longs use:

* **`sale(A)`**, the actual swap output of selling `A` into the current pool, after price impact and with no swap fee (decision 28), rounded down. It is used for utilisation, for the size of an interest sale and for default sizing. It is measured against the live pool with the lift still out.
* **The pool's reserves and weights**: `T`, `R` and `w_α`. The lift takes `α_lift = ⌊L × R / T⌋` with `L`. The cover (section 4) counts alpha with them. It does not value the alpha.
* **`spot`**, the subnet pool's current price, only inside the swap.

`SubnetMovingPrice`, mainnet's existing moving price, seeds the shorts' slow deregistration price average; it is not the settlement price itself (v2.3 section 10). Longs do not read it.

Deregistration ranking is unchanged: `get_network_to_prune` stays exactly as on mainnet `main`. The diff to pallet-subtensor's prune logic must be zero. Emission keeps its own prices. A lift removes TAO and alpha in proportion, so it does not move the price the ranking uses.

## 3. Who can open, and how much

`open_long(netuid, lifted_tao, collateral_alpha, hotkey)` checks, in this order:

1. `IsLongingEnabled` is true, and the chain recorded the subnet's pool at the start of this block (`SPEC-v2.3.md` section 2). Otherwise `LongingDisabled`. No long opens in the block in which the first switch of the pallet is turned on (FILL-IN 10).
2. The subnet is not being dissolved. Otherwise `DissolutionInProgress`.
3. The subnet is not root and `SubnetMechanism != 0`. Otherwise `SubnetNotInEmission` on root, or `StableSubnetNotAllowed` on a stable one-for-one pool. Both kinds of long, and shorts, are refused on every stable-mechanism subnet. Emission eligibility is not an admission condition for either kind of long: opens work before `start_call`, with subtokens disabled, and with registration disallowed. A subnet with no start-of-block pool record, including one that does not exist, cannot open a position.
4. The caller has no open long on this subnet. One long per coldkey per subnet; otherwise `PositionExists`. The caller is also within the per-holder position limit: 32 positions, shorts and longs together; otherwise `TooManyPositions`. A short on the same subnet does not block a long.
5. `L > 0` and the lift leaves `T_after > 0` and `R_after > 0`. Otherwise `InvalidAmount`.
6. **Minimum size:** `L ≥ min_notional`, default **10 TAO** (the same parameter as shorts). Otherwise `BelowMinNotional`.
7. **Lift cap** (section 5). Otherwise `LongInterestCapExceeded`.
8. **Cover** (section 4). Otherwise `CoverageNotMet`.
9. The caller has at least `A` staked on `hotkey` on this subnet, free to leave: stake that a conviction lock or a miner collateral holds does not count. Otherwise `InsufficientStake`.

Then the chain takes `A` out of the named hotkey's stake onto the position's books, lifts `L` TAO and `α_lift = ⌊L × R / T⌋` from the pool (price unchanged except for at most a 1-rao rounding effect), pays `L` to the holder's free balance, records the position and schedules its first interest charge (section 7). Event: `LongOpened { who, netuid, lifted_tao, lifted_alpha, collateral }`.

There is no minimum pool size, no deposit, no increase and no age gate. The open pays no TAO in: a long has no interest balance. When longing is switched off, only new opens stop. Close, interest, default, expiry and deregistration settlement all keep working.

## 4. Cover

The cover of a long counts alpha. It is called the **dump cover** (decision 19 of 2026-12-02 UTC; it replaces the 4× sale-value cover). Each position must satisfy, at open:

`A + α_lift ≥ ⌈X × (1 − (1 − l)^(1 / w_α)) × dump_cover_bps / 10,000⌉ + h`

Otherwise the open is refused with `CoverageNotMet`.

**The parts.**

* `l = L / T`, with `T` the pool TAO **before** this open's lift.
* **Two pools.** The right side is computed twice: with `T`, `R` and `α_lift` of the pool at the start of the block (decision 37), and with those of the live pool (FILL-IN 13). The open must pass both. With no trade earlier in the block the two are the same pool.
* `w_α` is the alpha weight of the subnet's pool, read from the pool. On a constant-product pool `w_α = 0.5` and the factor is `2l − l²`. The chain computes the power with the pool's own fixed-point function.
* `X` is the subnet's **current alpha supply**, read at the open only (decision 27):

  `X = issuance`

  * `issuance` is the chain's own count of the subnet's alpha: `SubnetAlphaIn + SubnetAlphaOut`, plus the alpha the swap holds in its reservoir. `SubnetProtocolAlpha` is not added: the protocol buys its alpha out of the pool, so that alpha is already in `SubnetAlphaOut`.
  * `X` counts no alpha that comes later. It has no term for the emission over the life of the long and no room for the alpha that shorts mint. Both terms were removed on 2026-12-03.
* `dump_cover_bps` is a sudo-settable parameter, default **10,000**. Zero turns the whole check off, the headroom with it.
* `h` is the **interest headroom**: the alpha whose sale raises the most interest the long can owe, on the pool as it is after a dump.
  * The most interest is every block of the maximum duration at the rate cap: `I_max = ⌈L × rate_cap_bps × max_long_duration_blocks / (10,000 × 2,628,000)⌉`.
  * **So the cover grows with the duration** (decision 42). A longer `max_long_duration_blocks` asks for more alpha at an open, and at a duration whose `I_max` the dumped pool cannot pay, no long opens. The headroom counts the maximum duration in force at the open, and no block more: not the day of the end window (section 9), and not the blocks root adds by a later raise of the duration (FILL-IN 45).
  * The pool after a dump holds all the alpha but this long's: `R_d = max(X − (A + α_lift), R_after)`. Its TAO is what the pool's invariant leaves it: `T_d = ⌊T_after × (R_after / R_d)^(w_α / w_τ)⌋`. `T_after` and `R_after` are the reserves after this open's lift.
  * `h = net + 1`. `net = R_d × ((T_d / (T_d − I_max))^(w_τ / w_α) − 1)` is the alpha the pool's invariant asks for `I_max` TAO, rounded up. An interest sale pays no swap fee (decision 28), so `h` has no fee in it.
  * If `I_max ≥ T_d`, the dumped pool cannot pay that interest at any size of sale. No amount of alpha covers the lift, and the open is refused.

**Why this amount.** A trade leaves the pool's invariant `T^w_τ × R^w_α` as it is. The lift takes the share `l` of both reserves, so it lowers the invariant by the factor `1 − l`. If the holder never repays, the pool must get alpha in place of the TAO. Alpha is worth least to the pool when the pool is full of it: when all the alpha the subnet has has been sold into it. That pool holds `X` less this long's alpha. Adding `c` alpha to it raises the invariant by the factor `(X / (X − c))^w_α`. That gives back the factor `1 − l` when `c = X × (1 − (1 − l)^(1 / w_α))`. A pool that holds less alpha needs less. So a long that holds this much alpha at its default makes the pool whole, whatever part of the alpha of the open was sold into the pool and whenever.

Interest is paid by sales of collateral. After a dump the alpha is cheap, so the interest sells more of it. `h` is the alpha the most interest can sell on the dumped pool. After all the interest, the dump cover is still there.

**Rounding and scope.**

* Every part is rounded up, in the pool's favour.
* The cover is checked only at open. `A` is fixed at open and is not rechecked. Later changes (alpha the chain emits, alpha that shorts mint, a longer maximum duration) do not close or recheck open longs.
* The check reads no price and no sale value. The moving price does not change the count. A pump moves the pool TAO, and so the lifted share `l`: a pump of the same block as the open is left out by the pool of the start of the block (decision 37).
* The cover grows faster than the lift: two lifts need more alpha than one lift of their sum. A split of one long over many coldkeys gets no more lift for the same alpha.
* There is no whole-book rule. Existing longs are not rechecked when a new long opens.
* `quote_open_long` reports `α_lift` and the alpha the right side asks for. The open needs `A + α_lift` to reach it.

**Size at launch settings.** A constant-product pool of 50,000 TAO and 500,000 alpha, with 1,400,000 alpha outside it. A lift of 100 TAO is `l = 0.2%`. `X` is 1,900,000 alpha. The dump cover is `1,900,000 × 0.003996 ≈ 7,592` alpha and the headroom is about 551 alpha: 8,143 alpha. The lift itself supplies 1,000 of it. The holder locks about 7,143 alpha, worth about 714 TAO at the spot price.

Why an alpha count and not a sale value is in section 13.

## 5. Lift cap

Each subnet keeps a running sum `LongLiftTotal[netuid]`, equal to Σ `L` over all its open longs. A new open is refused if

`LongLiftTotal + L_new > max_long_share_bps / 10,000 × T_after`

* `L_new` is this open's lifted TAO.
* `T_after` is the pool TAO after this open's own lift. The open must be within the cap on **two** pools: the pool at the start of the block (decision 37), and the live pool (FILL-IN 13).
* The default for `max_long_share_bps` is **100 (1%)**. It is sudo-settable (section 14).
* **The share can be above 100%, up to a hard bound of 90,000 bps (900%)** (decision 42; FILL-IN 44). The lifted TAO comes out of the pool, so a share of `s` lets the longs lift at most `s / (1 + s)` of the TAO, and of the alpha, the pool would hold with no long: 1% of it at the default, half of it at 10,000 bps, nine tenths at the bound. The pool always keeps at least a tenth.
* Why longs keep a bound and shorts do not: a short gets TAO by a sale, which lowers the price as it goes, and the TAO stays locked in custody. A lift does not move the price, and the holder keeps the TAO. Only the dump cover makes a large lift dear, and root can turn the dump cover off. With no bound and no cover, one long could lift all of a pool but one rao, and a pool below the swap's minimum reserve trades for no one.

The sum uses stored `L`, not current value, so it does not creep as the price moves. It changes by exactly the change in a position's stored `L`:

* `+L` on open;
* `−L` on close, expiry, default and deregistration settlement.

The entry is removed when the subnet's lending record is dropped.

**Math (50/50 constant-product pool).** Lifting `L` TAO and matching alpha leaves the price unchanged. `T_after = T0 − ΣL` and the cap is `ΣL ≤ s × (T0 − ΣL)`, that is `ΣL ≤ T0 × s / (1 + s)`:

| `s` | `ΣL` at most | Pool TAO after | Price at open |
|---|---|---|---|
| 1% (default) | `T0 / 101` | `0.990 T0` | unchanged |
| 50% | `T0 / 3` | `2/3 T0` | unchanged |

The pool is thinner, so a later trade of a given size moves the price more. A same-block add of TAO to the pool does not enlarge a long: the cap is on the pool of the start of the block (decision 37).

The cap is shared by every long on the subnet. One long can fill it and keep others out. There is no rule against this: at launch settings 1% is the size of the experiment, and the cap is raised by sudo as longs prove themselves. Lowering the cap below the live sum does not close open longs; it only refuses new opens.

The dump cover (section 4) does not depend on the cap. The tests run the exit attack of section 13 at caps of 1%, 5%, 10% and 20%.

## 6. No top-up, and close

* **There is no top-up and no withdrawal**, for longs and for shorts (design change of 2026-12-02 14:14 UTC). A position is opened, and then it is closed in full, expires, defaults or is settled at deregistration. `A` is fixed at open. After that `A` only falls, by the alpha sold for interest.
* **Close** `close_long(netuid)` closes the **whole** position. There is no partial close. Steps:
  1. Settle accrued interest from `A` (section 7): the chain sells the alpha that pays it and burns the TAO. The interest sale always counts as done (decision 25). A close is never refused for its interest, and no interest is taken from the holder's free balance.
  2. Take exactly `L` TAO from the holder's free balance. The holder's account stays alive. Refuse with `InsufficientBalance` if they cannot pay it. A refused close changes nothing.
  3. Put **exactly** `L` TAO and **exactly** `α_lift` back into the pool. The price may move. The move is bounded by the lift cap (at the 1% launch cap, even a price that halves during the loan moves the close price by about half a percent). No alpha is burned or created.
  4. Return what is left of `A` to a stake of the holder that the holder can use (decision 38): the original hotkey, or the owner hotkey of the subnet if the original hotkey cannot take it. If neither can take it, the close is refused with `HotKeyAccountNotExists` and changes nothing (FILL-IN 23). Remove the position, its interest schedule and its expiry entry, and lower `LongLiftTotal` by `L`.
  Event: `LongClosed { who, netuid, lifted_tao, lifted_alpha, interest_burned, collateral_returned }`.
* A close is refused with `DissolutionInProgress` while the subnet is being dissolved (section 10).

## 7. Interest

The rate formula is symmetric with shorts in `SPEC-v2.3.md` section 7, with the long side's independent APR and cap. Only utilisation and the payment source differ.

**Base rate.**

`base = min(max(apr, y), cap)`

with long `apr_bps` = **18%** and long `rate_cap_bps` = **200%** at launch, the default of the short cap (update 44). A staker yield above 18% therefore passes through to both kinds of long up to the cap, exactly as it does to shorts. The stored `yield_margin_bps` remains for storage/API compatibility but does not contribute. The cap is also the rate used for dump-cover headroom and settlement.

`y_long` is a simple approximation of the subnet's staker yield for longs. Shorts use a separate multiplier (v2.3 section 7). Jacob ordered the split on 2026-12-10 (re-confirmed 2026-12-11 for `release-505`):

`y_long = X_long × r`, in bps: `y_long_bps = X_long × r × 10,000`

* `r` is the subnet's root proportion, the chain's own `root_proportion(netuid)`: `w × T_root / (w × T_root + alpha issuance of the subnet)`, with `w` the TAO weight and `T_root` the TAO on the root subnet. It is a fraction from 0 to 1.
* `X_long` is `LongYieldPerRootProportion`, sudo-settable, default **2**. **FILL-IN:** bounds `0..=1_000`.
* Long base rate = `min(long_cap, max(long_apr, y_long))`.
* `y_long` reads nothing else: no emission, no emission-set check, no `SubnetAlphaOut` and no validator share.
* `y_bps` is rounded to the nearest bps. At the default multiplier of 2 it is at most 20,000.
* Examples at `X_long = 2`: `r = 12.83%` gives `y = 25.66%`; `r = 96%` gives `y = 192%`. Under the launch long cap of 200% the base equals the yield in both cases, as for a short.

The parameters `apr_bps` and `rate_cap_bps` are in `LongParams` and set by `set_long_params`, independently of shorts. `charge_interval_blocks` and `min_notional` remain shared in `LendingParams`. `X_long` is set by `set_long_yield_per_root_proportion`. **FILL-IN:** `y` reads current storage and has no trailing window. Dump-cover interest headroom still uses `rate_cap_bps`, not the staker yield.

**Rate.** With utilisation `u = L / sale(A)`, on the `A` the position holds now:

`rate = min(cap, base × max(1, u))`

`sale(A)` is measured on the live pool with the lift still out. If `sale(A) = 0`, `u` is treated as above the cap and `rate = cap`: that check-up charges the top rate. The rate is linear above `u = 1` and has no exponent parameter. The rate is not scaled by how full the lift cap is.

At open the dump cover puts `u` at about `1 / (2X/R − 1)` on a constant-product pool: about 1/7 on a pool that holds a quarter of the subnet's alpha, and never much above 1. The rate stays at `base` until `sale(A)` falls to `L`. After that it rises toward the cap as the loan gets close to underwater.

**Accrual.**

* Interest accrues per block on `L`. It is due in TAO: `L × rate / (10,000 × 2,628,000)` for each block.
* The base rate and the cap of every block count in full. Each subnet with open positions keeps running sums of them in its debt index (the index of v2.3 section 7), stepped once per block per subnet. No long is visited per block.
* The utilisation `u` is read once when a position accrues: at a scheduled charge, a close and an expiry. It applies to the blocks since the position's previous accrual. `sale(A)` is a swap simulation of one position's collateral; the chain runs it once per accrual, not once per long per block.
* With `u ≤ 1`, the usual case, the amount is the sum of the per-block amounts at the base rate, to the rao.

**Charge.**

* Interest is **charged** once in every window of `charge_interval_blocks`, default **1,800 (4 times a day)**, at a random block of the window (decision 40).
* The windows are the chain's blocks cut into runs of `charge_interval_blocks`, the same for every position, short or long: window `n` is the blocks `n × interval` to `(n + 1) × interval − 1`. A long is charged once in each window after the one it was opened in, and after a charge its next charge is in the next window. There is no grid of each position any more.
* **The block of a charge is random and is decided at that block**, by the rule of `SPEC-v2.3.md` section 7, "The schedule": at each block of the window, a long that has not been charged in the window is charged with probability one over the blocks the window has left. The coin reads the hash of the parent block, mixed with the id of the position and the window. No one knows the block ahead of time.
* The amount is everything owed since the charge before. Two charges of a long are between 1 and `2 × interval − 1` blocks apart.
* The charges of a block run in `on_initialize`. There is no per-block budget (decision 41): every long the draw picks in a block is charged in that block.
* A charge that runs late is one charge, for all the blocks since the charge before.
* A close and an end by the chain also settle the accrued interest first, the same way. A deregistration settlement charges no interest (section 10).

**What a check-up does** (decisions 29 and 40). A charge is the check-up of a long. It runs once in every charge window, at a random block. It charges the interest of the blocks since the long's last accrual. If the charge leaves the long no collateral, the long defaults (section 8). A long that has reached its maximum duration is ended in its end window (section 9).

**Payment: a sale of collateral.** The interest of a long is paid from `A` (design change of 2026-12-02 14:14 UTC, corrected at 14:17 UTC). There is no TAO interest balance.

1. `due` is the interest accrued since the previous accrual, in TAO.
2. The chain takes from `A` the least alpha whose sale into the live pool pays at least `due`, or all of `A` if no part of it does. The alpha is rounded up.
3. The chain **sells** that alpha into the pool. The sale is a trade of the chain: it pays **no swap fee** (decision 28) and has no price bound. The alpha goes into the pool as in any sale, and the price moves as in any sale. The alpha is not burned.
4. The chain **burns** the TAO the sale paid. It leaves total issuance, and no pool and no account is credited.
5. **The interest sale always counts as done** (decision 25). The alpha of step 2 leaves `A` and goes into the pool, whatever the pool pays for it:
   * if all of `A` sells for less than `due`, all of `A` is sold, what the sale paid is burned, and the rest of `due` is not owed;
   * if the pool fills only a part of the sale, the rest of that alpha goes into the pool's reserve with no TAO out;
   * if the pool refuses the sale, all of that alpha goes into the pool's reserve with no TAO out, and nothing is burned.

   In each case the interest of those blocks is paid. A long carries **no unpaid interest**: there is no carried interest and no interest debt, at a charge, at a close or at an expiry. Nothing is ever taken from the holder's free balance for interest.

The TAO burned is the TAO the sale paid. When the collateral can pay, it is at least `due`, and above it only by the rounding of the alpha. Event: `LongInterestCharged { who, netuid, burned, alpha_sold, rate_bps }`.

**Sizing a sale.** "The least alpha whose sale pays an amount" is found against the swap's own simulation. The search starts at the pool invariant's own answer and corrects it with at most 6 simulations. If that does not reach the amount, a bisection of `A` with 10 simulations does; its result pays the amount and is above the least such alpha by at most `A / 2^10`. The same search sizes the collateral a default keeps (section 8). The weights count both limits.

**A charge that leaves no collateral is a default.** If a scheduled charge takes all of `A`, the long defaults (section 8). A dump alone does not cause this: the headroom of section 4 pays the most interest the long can owe on the pool after a dump of the alpha of the open.

**No swap fee, and no dust rule.** An interest sale pays no swap fee, so no fee alpha is sold for the block author. The dust-fee rule of decision 21 is removed with the fee (decision 28).

**Parameter changes apply at once** (decision 33). Every sudo change of a parameter applies in the block of the call, also a change that raises a rate, exactly as for shorts. There is no delay, no pending change and nothing to cancel. Changes in `y` or `u` are not parameter changes and apply at the next accrual.

## 8. Default

A long defaults in two cases: a scheduled charge that leaves it no collateral, or expiry (section 9). There is **no forced close** mid-life, and cover is not rechecked after open. Then:

1. Accrued interest is settled from `A` (section 7): collateral is sold and the TAO is burned. The interest sale always counts as done, so the long owes no interest after it. `D = L`.
2. `sale(A)` of the collateral that is left is measured on the live pool with the lift still out, with no swap fee, rounded down.
3. If `sale(A) ≥ D`, the chain keeps the least `a* ≤ A` such that a simulated sale of `a*` would pay at least `D`. `a*` is rounded up, in favour of the pool. The rest `A − a*` is returned to the holder's stake on the original hotkey.
4. If `sale(A) < D`, the pool keeps all of `A` and the stakers take the gap `D − sale(A)`. The holder is refunded no alpha. This is also what happens when the pool cannot make the trade at all (`sale(A) = 0`): **all of the long's alpha goes into the subnet's pool, and nothing goes to the holder** (decision 26).
5. `α_lift` and the kept alpha (`a*` or all of `A`) are deposited into the pool. `L` is not returned. The kept alpha goes into the pool in place of the missing TAO. The price will fall; that is the default.
6. The position, its schedule and its expiry entry are removed, and `LongLiftTotal` falls by `L`.

A default at a charge that took all of `A` has no collateral left: nothing is kept and nothing is refunded, and the stakers take the gap `L`.

**Where the refund goes** (decision 38). The refund of a default, and the collateral a close returns, go to a stake of the holder that the holder can use: one it can unstake or move.

* The first choice is the original hotkey. If a hotkey swap retired it, the chain makes it the holder's hotkey again when its hotkey rules allow (decision 24).
* If the original hotkey cannot take the stake, the stake goes to the **owner hotkey of the subnet**, for the same coldkey. The event `CollateralReturnedToOwnerHotkey { who, netuid, hotkey, owner_hotkey, alpha }` reports it. The original hotkey cannot take the stake when its address is reserved as the destination of a coldkey swap, when the holder is at its limit of staking hotkeys, or when the hotkey owner policy refuses it. The stake does not follow a hotkey swap of the validator.
* The alpha never lands on an address that is no hotkey account. Stake there cannot be unstaked or moved.
* The owner hotkey is read as it is stored. A subnet that stores none gives no placeholder account, and an owner hotkey that is no hotkey account is not used.
* If the owner hotkey cannot take the stake either, the long is not ended (FILL-IN 23). This is the one way a default can fail. A default that refunds nothing cannot fail.

**The hotkey stays on the holder's list** (decision 39). While a long is open, its hotkey stays on the holder's list of staking hotkeys (`StakingHotkeys`), also when the long took all the stake on it. It counts toward the limit of that list like any other entry. A coldkey swap sees it among the hotkeys it moves, so a swap into an account that has opted out of new staking hotkeys is refused. The hotkey leaves the list when the long has ended, no stake of the holder is left on it, and no other open long of the holder uses it (FILL-IN 25).

Event: `LongDefaulted { who, netuid, lifted_tao, lifted_alpha, alpha_kept, alpha_refunded, tao_burned }`. Defaults can be front-run. That is accepted: MEV shield covers it and defaults are rare.

The dump cover of section 4 is sized for this default. If the holder never repays, the alpha the pool keeps and gets back makes the pool whole, even after all the alpha the subnet had at the open has been sold into it. Section 13 has the reasoning and its limits.

## 9. Maximum duration and the end by the chain

The maximum duration of a long, of either kind, is `max_long_duration_blocks`. The default is **50,400 (7 days)**, with bounds 7,200 to 4,294,967,295 (decision 42). The largest value is about 1,630 years at 12 seconds a block: the chain then never ends a long by itself, and in practice no long opens while the dump cover is on (section 4; FILL-IN 45). "7 days" and "day 8" below are the default: read them as the duration in force and the day after it. This is a launch hyperparameter, sudo-settable, and is a separate store from the short duration.

* **Nothing ends a long before its maximum duration** (decision 40). For the first 7 days the holder is in control: it can close the long itself.
* **Day 8 is the end window.** From `opened_at + max_long_duration_blocks` the chain **defaults** the long (section 8) at a random block of the next day of blocks (7,200), decided at that block by the rule of `SPEC-v2.3.md` section 7, "The schedule". The long has always ended by the end of day 8. The chain does not try to pull `L` from the holder's free balance. Holders who want to repay close before day 7 ends.
* **How the window is cut** (FILL-IN 29). Longs opened in the same 600 blocks, counted from block zero, share the last block of their window. The window of a long starts exactly at `opened_at + duration` and is shorter than a day by `opened_at mod 600` blocks: between 6,601 and 7,200 blocks.
* The duration is read when the hook runs, as before. Raising it moves the windows of open longs later, and lowering it moves them earlier: every long whose window has ended is defaulted in the next block (decision 41).
* **There is no unpaid debt at the end** (decision 25). The interest of the last blocks is settled by a sale of collateral that always counts as done. What the long owes at its end is `L` and nothing else.
* If the refund of that default cannot go to a stake the holder can use (section 8), the end is refused and the long stays open (FILL-IN 23). The chain tries the default again at each charge of the long: a random block of every charge window.
* The ends of a block run in `on_initialize` as **one queue across shorts and longs** (decision 30, as it stands with decision 40; v2.3 section 9): the positions whose end fires at the block, the oldest set of 600 opening blocks first, and of one set the shorts first. Neither side goes first. Each side has its own duration, and a position whose window has not started never holds up a position of the other side.
* There is no per-block budget (decision 41). Every position whose end fires at the block is ended in that block, and so is every position left in a window that has ended. A sudo cut that ends the windows of thousands of positions ends them all in the next block, and nothing bounds the weight of that block in advance (FILL-IN 37).
* Longs on a subnet being dissolved are skipped. The dissolution settles them.

Event: `LongExpired { who, netuid, lifted_tao, lifted_alpha, alpha_kept, alpha_refunded, tao_burned }`. No one can time a trade against the end: its block is one of about 7,200 and is decided by the hash of the block before it.

## 10. Deregistration settlement

When a subnet is dissolved, every open position on it is settled by the dissolution **in one call, in one block** (decisions 20 and 22 of 2026-12-02 UTC). The call settles every short and every long and drops the subnet's lending records. There is no batch, no cursor, no record of progress and no share that waits for a later block. Nothing in the call can fail.

The call walks no staker and pays no staker. **What the positions owe goes into the subnet's pot.** The cleanup's own staker walk is mainnet's and is not changed. It then pays the pot as it does today: every staker by its alpha, and the alpha that is no stake (the protocol's alpha, and on a newer subnet the pool's own) its usual share.

The cleanup calls lending once, when it has counted the subnet's alpha and before it pays any of the pot. The count is mainnet's own, and the call gets it: `N_counted`, the alpha value of the stakers and of the alpha that is no stake.

**Long settlement follows Karl's simulated AMM repayment** (decision 49 of 2026-12-10–11), not the earlier share-on-`P+ΣL` then deduct-`L` rule of decision 23. Goal: continuity with closing just before removal.

Order within the call:

1. **No interest is charged**, on either side (decision 31). The interest that accrued since a position's last charge is simply not paid.
2. The shorts are settled per position from the slow price and alpha-reserve averages (`p̄` and `Ā`, v2.3 section 10). What they pay goes into the pot (`SubnetTAO`), after the excess-TAO burn of update 46.
3. Each long and buying long is sized against the same frozen snapshot `(p̄, Ā)`:
   * `α_debt = min(ceil(L × Ā / (⌊Ā × p̄⌋ − L)), A)` (or all of `A` when the pool cannot pay `L`);
   * equity `A − α_debt` participates in the pot split;
   * protocol-owned alpha `α_lift + α_debt` is capped by decision 48 (interest already returned counts) and, on post-June subnets only, added to the denominator; pre-June subnets exclude it.
4. The pot `P` (with what the shorts paid) is split over `N = N_counted + Σ equity + Σ protocol_α` (post-June) or `N = N_counted + Σ equity` (pre-June). Lifted TAO is **not** added into the share base.
5. The pot is lowered by what left it: the holders' equity payments.

For each long:

* **Share.** `share = ⌊P × equity / N⌋`, rounded down in the stakers' favour.
* **Holder.** The call pays the holder `share` out of the pot. The holder keeps walk-away `L` from the open. `LongSettledOnDissolution.paid` records `L`.
* `LongLiftTotal` falls by `L`, `LongCollateralTotal` falls by `A`, and the position is removed.

Example. With no long the pool held 1,000 TAO and 10,000 alpha. One long then lifted 100 TAO and 1,000 alpha, so the pot holds 900 TAO. On a newer subnet `N_counted` is therefore 9,000 alpha. The long's collateral is 2,000 alpha, so `N = 9,000 + 2,000 + 1,000 = 12,000` alpha. The counted alpha, the collateral and the returned lifted alpha are 75%, about 16.667% and about 8.333% of `N` respectively.

* The share is `⌊1,000 × 2,000 / 12,000⌋ = 166.666…` TAO, rounded down.
* The debt, 100 TAO, is deducted. The holder is paid about 66.666… TAO out of the pot.
* The holder ends with about 166.666… TAO: the 100 TAO it lifted and its payment. That is what its 2,000 alpha gets of 1,000 TAO over the no-long 12,000 alpha.
* The stakers and the pool's own alpha get the about 833.333… TAO that is left in the pot over `N_counted + 1,000 = 10,000` alpha. The stakers get exactly the amounts of the no-long run, apart from rounding.
* The returned lifted alpha's slice, about 83.333… TAO, is nobody's payment: it stays in the pot and is recycled by the cleanup as today.
* On the pot alone the share was lower by the long's part of the lift. The lift would be charged twice: once as the debt, and once as TAO missing from the pot.

The pot and the stakers:

* After the call, the cleanup splits what is left of the pot over `N_counted + Σ α_lift` on a newer subnet, and over `N_counted` on a legacy subnet. When the share of every long covers its debt, a staker gets exactly its no-long amount on a newer subnet, apart from rounding: the lifted TAO and the lifted alpha are both counted back.
* The lifted alpha gets no share. On a newer subnet its slice stays in the pot and is recycled by the cleanup; the stakers do not lose it to an inflated per-alpha share. On a legacy subnet it is not added to either denominator.
* When the share of a long is below its debt, the holder keeps lifted TAO that its share does not cover. That TAO is not in the pot, so the stakers get less per alpha than `(P + ΣL) / N`. The cover at the open (section 4) is what keeps this case rare.
* A long with a large `A` and a small `L` gets no more than its share. It cannot take more than the same alpha would as stake of the pot with the lifts in it.
* The sum of everything paid out of the pot is never more than the pot. No new TAO is minted. The lifted TAO is counted in the shares and is not in the pot. So when the share of one long is below its debt, what the other longs are owed can add up to more than the pot holds. The call then pays every long the same fraction of what it is owed: the pot over what all the longs are owed. The shortfall is spread over every long in proportion, and the order in which the call reads the longs does not matter (decision 36; open point 27; FILL-IN 19).
* What the positions put into the pot is split like the rest of the pot. The alpha that is no stake takes its share of it. Mainnet's cleanup recycles that share. For a legacy subnet, its rule for the refund of the owner's lock reads the pot (v2.3 section 10).
* The holder of a long is paid by the call, not by the staker walk. If the collateral were put back on the holder's stake, the walk would pay the whole share, and the debt could not be taken from a payment that comes blocks later.
* The call uses the same infallible balance operations as the rest of lending: saturating math, existence not required, no keep-alive or existential-deposit failure path, and the amount moved is the amount read. There is no retry queue and no forced-settlement call.
* `α_lift` is counted back in the denominator on a newer subnet, and in the cleanup's own count, but is never a payee. It is retired with the subnet and pays nothing. It stays counted in `SubnetAlphaOut`, with `A`, until the cleanup removes the subnet's counters. On a legacy subnet neither denominator includes it.
* A subnet with no position costs a few reads and writes.

**Weight.** The call is one step. Its weight is measured: a line in the shorts and a line in the longs of the subnet. It does not grow with the stakers, because the call does not walk them. By the measured weights it is about 41 ms for 50 positions. The caps and the minimum size bound the positions of a subnet: at launch settings each side holds at most 1% of the pool TAO, in positions of at least 10 TAO. The largest pool of mainnet (subnet 64, 188,917 TAO on 2026-12-02) can then hold 188 shorts and 188 longs: about 287 ms, 7% of a block. If sudo raises the caps or lowers the minimum size, a full subnet weighs more in proportion: at caps of 20% the same pool can hold about 3,150 positions on each side, about 4.8 s. The cleanup charges all of it to the block that runs the call.

Events: `ShortSettledOnDissolution` for each short (v2.3 section 10). For each long, `LongSettledOnDissolution { who, netuid, price, paid, refund }`. `price` is the TAO one alpha got in the split, `(P + ΣL) / N`. `paid` is the debt that was deducted and `refund` is what the holder got out of the pot: `paid + refund = share`, or less if the pot could not pay every long: then `refund` is the long's part of the pot (decision 36).

From the dissolution flag of the subnet to the settlement, no position of the subnet opens or closes, on either side: `close_long` and `close_short` are refused with `DissolutionInProgress` (decision 31). The scheduled charges and the expiries of the subnet do not run.

## 11. Issuance and accounting

* A long does not mint TAO. Open, charge, close and default move alpha between the pool reserve and the position's books; they do not mint alpha. Decision 48 burns excess restored alpha from the pool's reserve and recycles it (alpha issuance falls by the burn). At deregistration the excess is excluded from the pot split rather than burned from a live reserve; the subnet's remaining alpha is retired as today.
* `L` paid to the holder at open is existing pool TAO, not new TAO. On a successful close, that amount returns to the pool from the holder's free balance.
* Interest is burned and leaves total issuance: the TAO a sale of collateral paid. The pool pays that TAO and gets the sold alpha, as in any sale. That alpha counts toward the excess-alpha cap of decision 48. The sale pays no swap fee. A deregistration settlement charges no interest.
* **Swap fees** (decision 28). The trades the chain makes for a long pay no swap fee: every interest sale, also the one inside a holder's `close_long`. The lift of an open and the return of a close are not swaps, so they have no swap fee either. A long has no trade of its holder's that pays a swap fee.
* The alpha a long locks (`A` and `α_lift`) is held on the pallet's books, in the position's record. It is counted in the alpha outside the pool (`SubnetAlphaOut`), it is no account's stake, and it earns nothing. A long locks no TAO, so it has no custody account. `L` is not kept by the chain after open.
* **Coldkey swap** (decision 32; v2.3 section 11). A swap is refused at the request if the new coldkey has any open lending position, short or long. When the swap is carried out, a new coldkey with any open position stops the whole swap, which reverts: nothing moves. Otherwise all positions move from the old coldkey to the new one.
* Ranking and emission are unchanged from `main`.

## 12. Interaction with shorts

A long and a short may both be open on the same subnet, including by the same coldkey (one of each).

A matched long and short can thin a pool: the long lifts TAO and alpha, and the short sells minted alpha into the thinner pool. Both sides pay interest, so the pair is not free. That is accepted. The lift cap and the short open-interest cap each still apply on their own side.

There are no work budgets (decision 41). Charges and expiries of longs and shorts that the draw picks in a block all run in that block. The expiries of both sides are one queue, oldest `opened_at` first (section 9). The dissolution settlement has no budget: it is one call for both sides (section 10).

The short rate is not scaled by how full either cap is (v2.3 decision, 2026-12-02 UTC). The long rate is not scaled that way either.

## 13. Attack reasoning

The main use of a long is a team taking TAO out of its pool without lowering the price. That puts stakers at risk if the team can keep the TAO and leave the pool worse off.

**The exit attack.** A holder of much alpha opens a long and gets `L` TAO. It sells all its other alpha into the pool. It never repays. With no cover, the holder ends with more TAO than a plain sale of all its alpha pays, and the pool pays the difference.

**Why the dump cover stops it.** A trade leaves the pool's invariant `T^w_τ × R^w_α` as it is. The lift lowers it by the factor `1 − l`. At the default the pool keeps the long's alpha and gets `α_lift` back. Section 4 sizes `A + α_lift` so that this alpha gives the factor back, even when the pool already holds all the other alpha the subnet had at the open. With the invariant back, and the same alpha in the pool, the pool holds at least the TAO it holds after a plain sale of that alpha. The TAO the pool paid out is the holder's gain plus the interest that was burned. So the holder gains no more than a plain exit pays, and the pool does not lose.

* **The time of the dump does not matter.** The cover counts alpha for the worst pool: the one that holds all the alpha of the open. A dump right after the open, midway, just before the expiry or after the default has the same bound.
* **Interest cannot use up the cover.** After a dump the alpha is cheap and the interest sells more of it. The headroom `h` is the alpha the most interest can sell on the dumped pool. What is left still gives the factor back.
* **A split gains nothing.** The cover grows faster than the lift. Ten longs of a tenth need more alpha than the one long.
* **A pump gains nothing.** A holder can buy alpha first. The pool then holds more TAO and the cap allows a larger lift. But a pump is a trade: the invariant is as before. The cover is sized on the lifted share of the pumped pool and on all the alpha, the alpha the pump bought with it. The bound holds for the holder's TAO at the end less the TAO it pumped with.
* **A trade of the same block does not count** (decision 37). An audit found that a pump in the block of the open stretches the lift cap and the cover: the holder buys alpha, opens on the larger pool and sells the alpha back. The cap and the cover are therefore read from the pool of the start of the block. The other order is a dump in the block of the open: the pool of the start of the block is then the larger one, and a lift sized on it comes out of a pool that holds less TAO. The cover is sized for a dump after the open, not before it. So the open must pass on the live pool as well (FILL-IN 13). A test runs both orders.
* **The cap can be raised.** The bound does not depend on the cap. The tests run the attack at lift caps of 1%, 5%, 10% and 20%, on a constant-product pool and on pools of alpha weight 0.4 and 0.6, with each time of the dump. In every case the holder ends with no more than the plain exit, and the pool's invariant is not below its start. With the check off, the same holder takes TAO from the pool.

**What the cover does not cover.** `X` is the alpha supply at the open and nothing more (decision 27). Alpha that comes later is not covered: the alpha the chain emits while the long is open, and the alpha that shorts mint. The headroom `h` reads the maximum duration and the rate cap of the open: a duration or a rate cap that sudo raises later is not covered either. With `dump_cover_bps` below 10,000 the pool is made whole only in part. With zero there is no cover.

**Why interest cannot be skipped.** Interest is taken from `A` by the chain. The holder has no balance to leave empty, so a long cannot run without paying.

**Why an alpha count, not a value.** The first cover valued the collateral at its sale value and asked for four times the lift. A value is a price. A price can be pushed up before the open, and it does not hold after a dump, so the cap had to stay small. A count of alpha has neither weakness: a dump moves the price and does not change the count.

**Why no forced close.** Interest rises as `sale(A)` falls toward `L`, which pushes the holder to repay. There is no mid-life liquidation: the same choice as shorts. The default at the end is covered as above.

## 14. Parameters

All parameters are sudo-settable, and every change applies in the block of the call (decision 33). The long APR and rate cap are in `LongParams`; only `min_notional` and `charge_interval_blocks` are shared with shorts. The enable flag, dump cover, lift cap and duration are also long-specific. All numbers are launch hyperparameters.

| Parameter | Default | Bounds | Setter |
|---|---|---|---|
| `IsLongingEnabled` | false at launch | bool | `set_is_longing_enabled` |
| `IsBuyLongingEnabled` (section 20) | false at launch | bool | `set_is_buy_longing_enabled` |
| `dump_cover_bps` | 10,000 (the whole dump cover) | 0 – 100,000; 0 turns the cover check off | `set_long_params` |
| `max_long_share_bps` | 100 (1% of the pool TAO, at the start of the block and live) | 1 – 90,000 (a hard bound; FILL-IN 44) | `set_long_params` |
| `max_long_duration_blocks` | 50,400 (7 days) | 7,200 – 4,294,967,295 (never; FILL-IN 45) | `set_long_params` |
| `min_notional` | 10 TAO (shared with shorts) | 0.1 – 10,000 TAO | `set_lending_params` |
| `apr_bps` | 1,800 (18%), independent long rate | 1 – 10,000 | `set_long_params` |
| `yield_margin_bps` | 500 (5 pts), stored but ignored by both sides | 0 – 10,000 | `set_lending_params` |
| `rate_cap_bps` | 20,000 (200%), the short cap's default; independent of shorts (update 44) | `apr_bps` – 10,000,000 (100,000% a year; FILL-IN 20) | `set_long_params` |
| `charge_interval_blocks` | 1,800, shared | 1 – 7,200 | `set_lending_params` |
| `LongYieldPerRootProportion` (`X_long`) | 2 | 0 – 1,000 (**FILL-IN**, Jacob 2026-12-10) | `set_long_yield_per_root_proportion` |

There are no per-block work budgets (decision 41): `max_charges_per_block`, `max_expiries_per_block`, their hard maxima and `set_work_budgets` are removed.

Changing a default never rewrites a live chain's stored parameters. A fresh initialisation (the longs upgrade) writes these defaults. `IsLongingEnabled` starts false. Sudo switches it on. The start-up step runs at every runtime upgrade and writes only what is missing (`SPEC-v2.3.md`, update 30; FILL-IN 9).

`dump_cover_bps` is the first field of the stored long parameters. There is no migration of the long parameters (decision 47): no chain was released with an older layout, and the copy of the shared APR and cap into `LongParams` was cut. A genesis and an upgrade that finds no stored `LongParams` write the defaults: 10,000 for dump cover, an 18% APR and a 200% rate cap. A stored value is left alone; only root changes it.

## 15. Extrinsics, events, errors, storage

**Calls** (pallet-lending, in addition to v2.3):

* user calls: `open_long`, `close_long`;
* root calls: `set_is_longing_enabled`, `set_long_params`, `set_long_yield_per_root_proportion` (call index 19).

`set_lending_params` remains the setter for shared minimum size/charge interval and short-only APR/cap. Long APR/cap are set with `set_long_params`. Call index 13, which was `set_work_budgets`, is unused (FILL-IN 38). There is no top-up call for either side.

Runtime API views: `long_params`, `market(netuid)` also reports `LongLiftTotal`, long cap room, `long_staker_yield_bps` and the long base rate, `long_position`, `longs_of`, `quote_open_long` (the lifted alpha and the alpha the cover asks for), `quote_close_long`.

**Events:**

* switch and parameters: `IsLongingEnabledSet`, `LongParamsSet`, `LongYieldPerRootProportionSet`;
* positions: `LongOpened`, `LongClosed`, `LongInterestCharged`, `LongDefaulted`, `LongExpired`, `LongSettledOnDissolution`, `PositionRekeyed` (coldkey swap, shared);
* the return of collateral, for both kinds of long (section 8): `CollateralReturnedToOwnerHotkey`, `CollateralReturnRefused`.

**Errors:**

* `LongingDisabled`, `DissolutionInProgress`, `SubnetNotInEmission`, `StableSubnetNotAllowed`;
* `PositionExists`, `TooManyPositions`, `NoPosition`;
* `InvalidAmount`, `BelowMinNotional`, `LongInterestCapExceeded`, `CoverageNotMet`;
* `InsufficientStake`, `InsufficientBalance`, `InvalidParams`, `Overflow`. A long has no `CloseInsolvent`: that error is of the shorts only;
* a close whose collateral no hotkey can take fails with `HotKeyAccountNotExists`, an error of pallet-subtensor (section 8).

**Storage** (pallet-lending, in addition to v2.3):

* `IsLongingEnabled`;
* `LongParamsStore`;
* `LongPositions` (holder, netuid) → \{`L`, `α_lift`, `A`, `hotkey`, `opened_at`, accrual, `charge_by`\}. `charge_by` is the last block of the window of the next charge;
* `LongLiftTotal[netuid]`;
* `LongCollateralTotal[netuid]`, the running sum of `A` over the subnet's open longs. It rises by `A` at an open. It falls by the alpha an interest sale sold, and by the collateral a long still held when it ended (close, default, expiry, deregistration settlement). The entry is removed when it is zero. The deregistration settlement reads it for the split of the pot;
* longs share `HolderPositions`, `TotalPositions`, the debt index `DebtIndexes` (which also carries the rate sums of the longs), and the schedule of charges and ends, `Schedule` (`SPEC-v2.3.md` section 15). A long whose end was refused has no end to come. No storage records a dissolution settlement: it is whole in one call.

pallet-subtensor: `LendingInterface::uses_staking_hotkey(coldkey, hotkey)` tells the staking code whether an open long of the coldkey uses the hotkey; the code that drops an unused staking hotkey from a holder's list asks it (decision 39). One hook for lending in the dissolution cleanup, `on_dissolve`, called once, when the cleanup has counted the subnet's alpha and before its staker walk. It gets that count and settles the shorts and the longs (section 10). It returns the lifted alpha to count back into the cleanup's split on a newer subnet; the staker walk's payment logic is not changed.

## 16. Invariants

Each of these is checked in try-state and in tests.

1. Σ `L` over a subnet's open longs = `LongLiftTotal[netuid]`.
2. Each long's record holds exactly that position's `A` and `α_lift`. The alpha the longs of a subnet hold is outside the pool: Σ `A` + Σ `α_lift` ≤ `SubnetAlphaOut`. A long locks no TAO.
3. Every open ends with `A + α_lift` at or above the dump cover of the lift and its interest headroom (section 4), on the pool of the start of the block and on the live pool, unless `dump_cover_bps` is zero. One long of `A` split over any number of longs gets no more total lift than the one long. The check reads no price. A long that is never repaid, with all the other alpha the subnet had at the open sold into the pool at any time, leaves the pool's invariant no lower than before the open, and its holder with no more TAO than a plain sale of the alpha pays.
4. Every open ends with `LongLiftTotal ≤ max_long_share_bps × T / 10,000`, with `T` the pool TAO after the lift, on the pool of the start of the block and on the live pool.
5. A long never mints or burns alpha, and never mints TAO. Alpha issuance does not change at open, charge, close or default.
6. Interest charged = TAO burned = the TAO the sale of collateral paid. The pool's TAO falls by it and the pool's alpha rises by the alpha sold: all of it, with no swap fee. No charged interest reaches any account, and none is taken from the holder's free balance.
7. No long carries unpaid interest, at any time. After a charge, no open long has a collateral of zero; such a position has defaulted. `A` only falls, and only by the alpha sold for interest.
8. `apr ≤ base ≤ rate ≤ cap` at every accrual.
9. No open long is older than `max_long_duration_blocks` plus the end window of one day, unless its end was refused (FILL-IN 23), in a block where the hook ran and that follows no cut of the duration: such a cut is made good in the next block. There is no backlog of a per-block budget (decision 41). No long is ended by the chain before `opened_at + max_long_duration_blocks`.
10. A dissolution settles each of its longs exactly once, in the one settlement call of the subnet, on the share `⌊(P + ΣL) × A / N⌋` that the same alpha would get as stake of the pot with the lifted TAO of the longs in it, with `paid + refund = share` (the refund is lower only when the pot cannot pay every long: then every long is paid the same fraction of what it is owed), with no interest charged, and never fails. The debt `paid` is deducted and not moved. After the call the subnet has no position, no lending book and no record of the settlement. When the share of every long covers its debt, a staker gets at least the TAO per alpha that the collateral of a long got before its debt. The sum of everything paid out of the pot is at most the pot.
11. Parameters are within bounds. A change applies in the block of its call; there is no pending change.
12. Deregistration ranking is identical to mainnet's. Opening a long does not move the spot price or the moving price. An interest charge is a small sale of collateral, which moves the spot price as any sale does. Lending never writes the moving price that the ranking reads.
13. A successful close returns exactly the stored `L` and exactly the stored `α_lift` to the pool, and returns to the holder all of `A` that interest did not sell.
14. Σ `A` over a subnet's open longs = `LongCollateralTotal[netuid]`, through every open, interest sale, close, default, expiry and deregistration settlement.

## 17. Not in this spec

Not included: forced close or liquidation, partial close, increase, top-up of either side, withdrawal of `A` mid-life, a TAO interest balance, interest credited to the pool or to any account, interest burned as alpha, valuing collateral at spot, a sale-value cover multiple for longs, valuing collateral at the lower of the spot price and the moving price, valuing collateral behind the collateral already locked, paying collateral at the moving price at deregistration, a batched or resumable deregistration settlement, interest at the deregistration settlement, unpaid or carried interest of a long, interest taken from the holder's free balance, a swap fee on the trades the chain makes for lending, emission or short-mint terms in the dump cover, a rate tightening delay, a recheck of open longs when another long opens, putting the lift back at today's price (no burning or creating alpha on close), scaling the long or short rate with cap fill, minting TAO, a new price average, mint floors, mint gates, a deposit, a minimum pool size, an EMA or other extra threshold, and any other change to v2.3 shorts.

## 18. Decisions (Jacob, 2026-12-02 to 2026-12-05 UTC)

1. **Purpose.** A long is a team raising TAO from its own pool without lowering the price. Anyone may open.
2. **Mechanism.** Lift `L` TAO and matching alpha out of the pool; the holder receives `L`; price is unchanged and the pool is thinner.
3. **Collateral.** Alpha, valued at sale value, at least 4× `L` at open (`cover_bps` 40,000). Replaced by decision 19: the cover counts alpha.
4. **Interest.** Same rate formula as shorts; due in TAO; paid by a sale of collateral through the normal swap; the TAO is burned; a charge the collateral cannot pay is a default; rate raises wait 3 days. Changed on 2026-12-03: the sale pays no swap fee (decision 28), it always counts as done (decision 25), and rate raises apply at once (decision 33).
5. **Default.** Mirror the short: the pool keeps just enough of `A`, at sale value, to cover `D`; the rest is refunded; no forced close.
6. **Cap.** 1% of live pool TAO, raised later by sudo. One long can fill it.
7. **Duration.** 7 days, the same launch setting as shorts, sudo-settable on its own.
8. **Deregistration.** Stakers repaid first, remainder to the holder, in a batched walk like the one of the shorts. Replaced on 2026-12-02 by decision 17 (the collateral gets a pro-rata share of the pot, not the frozen `SubnetMovingPrice`) and by decision 20 (one call, no batches).
9. **Close.** Return exactly what was lifted. The price may move. No burning or creating alpha.
10. **Enable.** Sudo switch, starting false, in the same style as `IsShortingEnabled`.
11. **Eligibility.** All non-root, non-stable-mechanism subnets, independent of emission eligibility; one long per coldkey per subnet, minimum `L` of 10 TAO. A stable one-for-one subnet is refused for both long kinds and for shorts.
12. **Shipping (2026-12-02 12:58 UTC).** Longs ship in the same runtime upgrade as shorts. Each side has its own sudo switch; both start off at genesis and after the upgrade. This replaces "shorts ship first, longs are a later upgrade".
13. **Cover at open (2026-12-02 14:12 UTC).** `sale(A) ≥ M × L` values `A` on the pool after the lift, not before it. Replaced by decision 19. The rates at that point were `min(max(apr, y + m), cap)`; the margin is superseded by update 38.
14. **No top-ups (2026-12-02 14:14 UTC).** Neither side has a top-up: no `add_collateral`, no `add_long_collateral`, no `add_long_interest`. A position is opened, then closed in full, expired, defaulted or settled at deregistration. Collateral is fixed at open.
15. **Interest from the collateral (2026-12-02 14:14 UTC, corrected 14:17 UTC).** There is no TAO interest balance `I`. Each charge takes from `A` the least alpha whose real sale pays the interest due, sells it through the normal swap and burns the TAO received. The alpha is not burned. If `A` cannot pay, all of `A` is sold, the TAO is burned and the long defaults. A close, an expiry and a default settle accrued interest the same way first. Changed on 2026-12-03: there is no unpaid interest (decision 25), and a deregistration charges no interest (decision 31).

16. **Split-proof cover (2026-12-02).** An open valued its collateral as the sale after all the alpha already locked in the subnet's open longs. The valuation is replaced by decision 19: the cover no longer reads a sale value, and the dump cover is split-proof by itself. The running total of locked collateral per subnet (`LongCollateralTotal`), with its try-state check, stays: decision 17 reads it.
17. **Deregistration payout (2026-12-02).** The collateral of a long is not paid first at the frozen moving price. It is ordinary alpha in the split of the pot: it gets the pro-rata share every staker gets, in the same denominator. The long's debt is deducted from that share and goes to the stakers (since decision 22 it stays in the pot, which the cleanup's walk pays). The holder gets `max(0, share − D)`. Rounding is in the stakers' favour. Decision 23 changes what the share is computed on.
18. **Lower of spot and moving price at open (2026-12-02).** At open only, the collateral was valued at `min(spot, SubnetMovingPrice)` per alpha. Replaced by decision 19: nothing at an open reads a price.
19. **Dump cover (2026-12-02).** The 4× sale-value cover of a long and its parameter are removed. At open, `A + α_lift ≥ ⌈X × (1 − (1 − l)^(1 / w_α)) × dump_cover_bps / 10,000⌉ + h`, otherwise `CoverageNotMet` (section 4). `dump_cover_bps` is a new sudo parameter, default 10,000; zero turns the check off. The cover of the shorts is not changed. The purpose is that a long that is never repaid cannot take TAO from the pool, whatever is dumped and whenever, so the lift cap can be raised.
20. **One settlement, in one block (2026-12-02).** Lending's part of a dissolution is atomic: every short and every long in one call, with no batch, no waiting share and no progress record. Its full weight is charged. Mainnet's own cleanup loop is not rewritten. The first form of this decision also paid every staker share in the call; decision 22 replaces that part.
21. **Dust interest (2026-12-02).** A close one block after an open or after a charge failed with `CloseInsolvent`: the fee leg of the tiny interest sale failed and undid the sale. The fee alpha of an interest sale that cannot be settled for the block author went into the pool, and the sale stood. Replaced by decision 28: an interest sale pays no swap fee, so the rule has no use.
22. **What the positions owe goes into the pot (2026-12-02).** The one settlement call walks no staker and pays no staker. What the shorts pay goes into the subnet's pot, and the debts of the longs stay in it. Mainnet's existing staker walk then pays the pot as it does today, and the protocol's alpha takes its usual share. Lending keeps no batch, no cursor and no waiting share. The long rule of decision 17 stays: the collateral gets its pro-rata share of the pot as ordinary stake, less its debt. The reason is weight: to find the stakers of one subnet the chain reads about 300,000 stake rows on mainnet, which is more than a block.
23. **Deregistration share on the pot with the lifted TAO (2026-12-03).** The share of a long is computed on `P + LongLiftTotal`, the pot with the lifted TAO of the subnet's longs in it, and not on `P` alone. Then the long's debt, the lifted TAO it still owes, is deducted. The holder gets `max(0, share − debt)`, and the debt stays with the stakers. Before, the share was computed on a pot that was already lower by the lift, and the lift was deducted again: the long was charged twice (section 10).

24. **Rules that stay (2026-12-03).** If `sale(A) = 0`, that check-up charges the top rate. Utilisation is read once per check-up. The collateral of a long earns no emission. Collateral comes from the hotkey the caller names and goes back to it; the hotkey is created again for the holder if it is gone. Locked or bonded stake cannot be collateral. One coldkey may hold a long and a short on the same subnet, and the per-holder limit stays at 32 positions.
25. **The interest sale always counts as done (2026-12-03).** A close of a long never takes unpaid interest from the holder's free balance. The interest sale of `A` always counts as done, also when the pool trade fails or fills partly. The unpaid-interest guard, the carried and unpaid interest state and the `CloseInsolvent` check on longs are removed. There is no unpaid debt at expiry (sections 6, 7, 8 and 9). Jacob did not state these parts; each is the simplest choice:
    * The alpha put up for an interest sale leaves `A` and goes into the pool in every case: sold, or, for the part the pool did not take, into the pool's reserve with no TAO out. Nothing is burned for that part.
    * On a pool that takes no sale at all, `sale(A)` is zero, so no part of `A` pays the interest and the chain puts up all of `A`. A check-up or a close on such a pool moves all of `A` into the pool.
    * A scheduled charge defaults a long when it leaves the long no collateral. Before, the test was unpaid interest, which no longer exists.
    * `LongDefaulted` and `LongExpired` no longer have `unpaid_interest`.
26. **Default with a failed trade (2026-12-03).** If the pool cannot make the trade that sizes the kept collateral, all of the long's alpha goes into the subnet's pool, and nothing goes to the holder (section 8).
27. **Dump cover on the current supply (2026-12-03).** `X` is the subnet's current alpha supply, read at the open only. The term for the emission over the duration and the room for the alpha that shorts mint are removed (section 4).
28. **The trades the chain makes for lending pay no swap fee (2026-12-03).** Interest, default, expiry and settlement use a fee-free swap. The dust-fee rule of decision 21 is removed. The opens and closes of a user pay the normal fee (v2.3 section 11). Jacob did not state these parts; each is the simplest choice:
    * `sale(A)` is the fee-free sale value everywhere it is read: the rate, the size of an interest sale, the default sizing and the views.
    * The interest headroom `h` of the dump cover has no fee term.
    * The interest sale inside a holder's `close_long` is a trade of the chain: no fee. A long has no other swap: the lift and its return are not swaps.
29. **Check-ups (2026-12-03; the grid is replaced by decision 40).** Check-ups stay on the fixed grid of each position, `opened_at + n × charge_interval_blocks`. At a check-up, a position that has not expired pays normal interest; an expired position is closed if that is possible, and pays the top rate if it is not; a position with no collateral left defaults (section 7). For a long, see open point 9.
30. **One expiry queue (2026-12-03; the order inside a block is restated by decision 40 and FILL-IN 32).** Expiries run in one queue across shorts and longs, oldest `opened_at` first. Shorts no longer go first (section 9; v2.3 section 9).
31. **Dissolving subnet (2026-12-03).** Closes are refused on both sides, and the deregistration settlement charges no interest at all: the interest that accrued since the last charge is simply not paid. Shorts pay into the pot first. Then the collateral of the longs splits the pot like stake: a long gets its share minus its debt, in TAO, and the lifted alpha is not in the split. The interest charge is removed from the dissolution path (section 10). **The sentence that the lifted alpha is not in the split is superseded by decision 45 for subnets whose split counts the pool's own alpha.**
32. **Coldkey swap (2026-12-03).** A swap is refused at the request if the new coldkey has any open lending position. When the swap is carried out, a new coldkey with any open position stops the whole swap, which reverts. Otherwise all positions move from the old coldkey to the new one (section 11; v2.3 section 11).
33. **Sudo parameter changes all apply at once (2026-12-03).** The rate tightening delay is removed: `PendingLendingParams`, `rate_delay_blocks` and the pending logic are gone. The upper bound of `rate_cap_bps` is 10,000,000 (100,000% a year); the short default stays 20,000 (200%), and update 38 gave the independent long cap an 18% default, raised to 200% by update 44. The other bounds are unchanged (sections 7 and 14).
34. **Staker yield (2026-12-03).** `y = 2 × root_proportion`, a simple approximation of staker yield chosen on 2026-12-03, for shorts and for longs. It replaces the yield measured from the last block's emission. The base rate was then `min(max(apr, y + m), cap)`; update 38 removes the margin from both sides' formulas (section 7). `y_bps` is rounded to the nearest bps: this part Jacob did not state.

35. **Choices kept as coded (2026-12-04).** Decisions 23 to 34 and section 19 list choices that Jacob had not stated. Jacob reviewed them and decided on 2026-12-04 UTC to keep each of the choices below as it is coded. No code changed with this decision.
    * **Collateral that would sell for zero** (decision 25; sections 6, 7 and 8). If the collateral of a long would sell for zero at a check-up or at a close, all of it goes into the pool.
    * **An expired long defaults** (decision 29; section 9; open point 9). The expiry queue defaults an expired long. The chain never takes `L` from the holder's free balance.
    * **The dump cover** (decision 27; section 4; open point 1). `X` counts only the current alpha issuance of the subnet. It has no term for future emission and no term for the alpha that shorts mint.
    * **The interest headroom** (decision 28; section 4; open point 4). `h` has no swap-fee term.
    * **The expiry queue** (decision 30; section 9). Of a short and a long opened in the same block, the short is taken first.
    * **The deregistration share** (decision 23; section 10; open points 10, 27 and 28). `LongLiftTotal` is read once, before any long is settled. Each long is paid at most what the pot still holds, in the order the call reads the longs (replaced by decision 36: a pot that cannot pay every long is split in proportion). A long whose share is below its debt gets nothing and keeps the lifted TAO.
    * **The deregistration settlement** (decision 20; section 10; open point 14). It has no hard weight limit. It stays one call, and its measured weight is charged in full.
    * The decisions of the same day on shorts are in `SPEC-v2.3.md`, updates 27 and 28.

36. **A pot that cannot pay every long is split in proportion (2026-12-04).** When a subnet dissolves and the pot cannot pay every long what it is owed (its share less its debt), the shortfall is spread evenly over the longs, in proportion to what each is owed. It is no longer paid in the order the settlement reads the longs until the pot runs out (section 10). The rounding and the other parts that were not stated are FILL-IN 19.

37. **The lift cap and the dump cover read the pool of the start of the block (2026-12-05).** Decided by Jacob on audit finding L4. It is a rule for both kinds of long, the borrow (the walk-away long) and the buying long: the lift cap (the borrowing cap) and the dump cover of an open are computed on the pool that the chain recorded at the start of the block. A trade earlier in the same block does not move them. With no record for the block, the open is refused. Where the record comes from is FILL-IN 10. The second check, on the live pool, is not part of this decision: it is FILL-IN 13.

38. **The collateral of a long goes back to a stake the holder can use (2026-12-05).** Decided by Jacob on audit finding L1. When a long of either kind ends and its stored hotkey cannot take the alpha back as a usable stake position, the alpha goes to the owner hotkey of the subnet (`SubnetOwnerHotkey`), for the holder's coldkey. The cases the audit named: a hotkey swap retired the hotkey and its address was then reserved as the destination of a coldkey swap; the holder is at its limit of staking hotkeys; the hotkey owner policy refuses it. The long does not follow the hotkey swap of the validator. No failure is ignored. `SubnetOwnerHotkey` has a default value, a placeholder account: the entry is read as it is stored (`try_get`) and is used only if it is a hotkey account (its `Owner` row exists). If the owner hotkey cannot be used either, the chain refuses and does not strand the alpha; how it refuses is FILL-IN 23. On the dissolve path lending settles every long before the cleanup removes `SubnetOwnerHotkey` (the settlement runs in the phase that counts the subnet's alpha, and the removal is in a later phase), and a dissolution pays a long in TAO, so it returns no alpha to a hotkey. Section 8 has the rule. Before, a failure to make the hotkey the holder's again was ignored, and the alpha landed on an address where `remove_stake`, `move_stake` and `unstake_all` refuse it.

39. **The hotkey of an open long stays on the holder's list of staking hotkeys (2026-12-05).** Decided by Jacob on audit finding L2, for both kinds of long. Before, a long that took all the stake on its hotkey removed the hotkey from the list. A coldkey swap into an account that has opted out of new staking hotkeys then passed that account's check, and the hotkey landed on its list when the long ended, for up to 32 longs. There is no separate check in the coldkey swap: the hotkey is on the list, so the swap's own check sees it. The list is cleaned up when the long ends and no stake remains, the limit of the list counts the hotkey like any other entry, and the fallback of decision 38 still works. The parts that were not stated are FILL-IN 25.

40. **Charges and ends at a random block (2026-12-05).** Decided by Jacob, for shorts and for longs of both kinds, wherever they have interest charges and a 7-day end. Goal: no one can time a price pump against a trade the chain is forced to make, or time a default. One rule, with one shared helper: **once in a window, at a random block, decided at that block.** At each block inside a window, using the hash of the parent block, mixed with the position's id and the window, the position fires with probability one over the blocks left in the window, this block included. It fires exactly once in the window, every block is equally likely, and it has fired by the window's last block. Nothing about the chosen block is stored or computable ahead of time on chain.
    * **Interest** (section 7). The fixed grid of each position is replaced by one charge in every window of `charge_interval_blocks` (1,800), at a random block. The amount charged is everything owed since the charge before. Defaults still happen only at a charge. The retries of a refused end (FILL-IN 23) still ride on charges.
    * **The 7-day end** (section 9). Nothing during the first 7 days. Day 8 is the window: the chain defaults the long at a random block of it, and always by its end. Holders that want to repay close before day 7 ends: before that they are in control, after that they accept the risk.
    * **Accepted by Jacob:** the author of the previous block sees its hash first and could grind it, and that is not an issue; holders cannot know their exact end; random firing can put several charges in one block, which evens out statistically and is better overall.
    * The same decision for shorts is update 34 of `SPEC-v2.3.md`. Every rule that Jacob did not state is a fill-in: FILL-INs 26 to 36, in section 20.
41. **No per-block budget (2026-12-05).** Decided by Jacob on 2026-12-05 UTC: "no per-block budget: every position the draw picks in a block is processed in that block; this removes the ticket-grinding crowd-out attack." For shorts and for longs of both kinds, for charges and for ends.
    * Every position whose ticket is on the arc of a block is processed in that block, and so is every position left at the last block of its window or in a window that has ended. Nothing waits for a later block because a block is full.
    * It removes the attack of FILL-IN 31: positions opened with tickets just before a victim's no longer use up a budget and push the victim to a block anyone can compute. They fire with the victim and change nothing about its block.
    * Removed: `max_charges_per_block`, `max_expiries_per_block`, `WorkBudgetsStore`, `set_work_budgets` with its benchmark and weight, the runtime hard maxima, the `budgets` field of the `params` view, and `btcli lending set-work-budgets`.
    * Kept: the random block of each window, the shared windows, the random end in day 8, the ends before the charges, the order inside a block, the retries, and longs following the same rule.
    * It supersedes the budget parts of FILL-INs 26, 29, 30, 31, 32 and 36. Every rule that Jacob did not state is a fill-in: FILL-INs 37 to 42, in section 20. The same decision for shorts is update 35 of `SPEC-v2.3.md`.

42. **Wider bounds of the caps and of the durations (2026-12-07).** Decided by Jacob: the release starts with shorts at a 1% cap and 7 days and longs at a 1% cap, and root raises the caps and the durations step by step after it. The bounds of `set_short_params` and `set_long_params` widen. The launch values do not change. The three upper bounds are fill-ins (FILL-INs 43 to 45).
    * `max_short_share_bps`: 1 to 4,294,967,295 (was 10,000). `max_long_share_bps`: 1 to 90,000 (was 10,000). Both durations: 7,200 to 4,294,967,295 (was 2,628,000).
    * **What was checked for large values.**
      * *Block numbers.* The runtime's block numbers are 32 bits. Every sum of an opening block and a duration, and every sum of the end windows, is made in 64 bits and saturates. Nothing wraps. An end window that would start after the last block number never starts; the views report the last block number for it.
      * *The end windows.* A set of ends that has not started costs the hook one read for each of the two end lanes, however long the duration.
      * *The caps.* `total × 10,000 ≤ share × pool TAO` is in 128 bits: the largest product is below 2^96.
      * *Weights.* No weight and no benchmark depends on a duration or on a share. The benchmarks set a cap of 10,000 bps and run at the launch durations.
      * *The interest headroom.* `I_max` that does not fit, or that the dumped pool cannot pay, refuses the open. It is never read as zero.
    * **What a large value costs. Each point awaits Jacob.**
      * *More open positions.* The count of open positions on a subnet is limited by the caps and by `min_notional`. With wider caps and longer lives it grows. The settlement of a dissolved subnet has no weight limit (decision 35), and the hook has no per-block budget (decision 41): both grow with that count.
      * *More minted alpha.* With a high cap the shorts of a subnet can mint up to the alpha supply cap of 21,000,000. A mint that crosses a halving line halves the subnet's emission while the short is open (`SPEC-v2.3.md`, update 33): with a high cap that is easy to do.
      * *A cut after a raise.* A lower duration ends, in the next block, every position whose window has ended, with no budget (FILL-IN 37). After months of raises that can be every open position at once. Raise in steps; do not cut by much while many positions are open.
      * *Longs get dearer.* The cover of a long holds the interest of the whole duration at the rate cap. On the pool of the tests (50,000 TAO and 500,000 alpha, on a subnet with about 900,000 alpha) a long of 100 TAO needs 7,143 alpha at 7 days, 8,953 at 30 days, 16,002 at 120 days and 34,926 at a year, with the rate cap at 200%. With a flat rate of 18% (`apr_bps = rate_cap_bps = 1,800`) it needs 6,642, 6,805, 7,443 and 9,177.
      * *Open longs are not covered for a raise.* The cover is checked at the open only (section 4). A long opened under 7 days and kept open under a longer duration has headroom for 7 days of interest at the cap. Interest above that is paid out of the alpha the dump cover counted.
      * *The dump cover off.* With `dump_cover_bps = 0` nothing but the lift cap limits a lift. At a cap of 900% and no cover, longs with next to no collateral could take nine tenths of a pool's TAO and keep it. The risk of turning the cover off grows with the cap.
      * *A refused end and a raise.* A long whose end was refused (FILL-IN 23) has no scheduled end. If root raises the duration, that long is not due any more and is not retried until it is due again. The try-state check "position with no scheduled end" would report it.
43. **The interest of a short is burned as TAO (2026-12-07).** Decided by Jacob (`SPEC-v2.3.md`, update 37). Nothing changes for a long: its interest was already burned as TAO, after a sale of collateral. The two differ in one way: the interest of a short leaves its TAO collateral and never reaches the pool; the interest of a long is alpha sold into the pool for TAO, and that TAO is burned.
44. **The long rate cap defaults to 200% (2026-12-09).** Ordered by the owner. The default `rate_cap_bps` of `LongParams` is 20,000 (200%), the default of the short cap; the long `apr_bps` stays 1,800 (18%). A long pays `min(cap, max(18%, y))`, exactly as a short does, so a staker yield above 18% now passes through to longs up to the cap. Section 7 and section 14 say so.
    * The start-up step writes the long defaults, with the 200% cap, on a chain that stores no long parameters. Stored long parameters are left alone. The copy from the old three-field layout that this decision first kept was cut by decision 47. The short side does not change: its cap defaults to 20,000.
    * The cover of a long holds the interest of its whole duration at the rate cap (section 4), so at the default parameters the interest headroom of a long's cover is about 11 times what it was at 18%.

45. **Lifted alpha counted back at deregistration (2026-12-08 UTC).** Decision 31's "the lifted alpha is not in the split" is replaced for subnets whose split counts the pool's alpha, and the rule was kept on 2026-12-09 after review: on those subnets `N = N_counted + Σ A + Σ α_lift`, and the cleanup's walk counts `Σ α_lift` back too. The lift had lowered the counted pool alpha and so made every alpha's slice bigger; a walk-away long could end ahead of a plain staker with the same alpha. With the lifted alpha counted back, holders and stakers get their no-long amounts, and the lifted alpha's slice stays in the pot and is recycled. Legacy subnets, whose split excludes pool alpha, are unchanged (section 10).

46. **The chain's end of a short burns the pool's TAO gain (2026-12-09).** Decided by Jacob on 2026-12-09 15:41 UTC (`SPEC-v2.3.md`, update 39). The proposal: "Cap the TAO that goes back into the pool at what the short took out when it opened, and burn anything above that. Sam still loses the same amount, but nobody on the subnet profits from squeezing him." Jacob's answer: "yes do this. Make that change now and push to the branch". At the chain's close of a short at its end, and at every retry of an overdue short, the pool keeps at most the TAO the short took out at its open, and `max(0, cost − P)` is burned. The holder's cost, refund and interest do not change. A close by the holder, a default and the deregistration settlement are not capped. The choices Jacob did not state are FILL-INs 47 to 54.

47. **The long-rate migration is cut (2026-12-09).** Decided by Jacob on 2026-12-09 16:40 UTC (`SPEC-v2.3.md`, update 40): "Cut the long-cap migration... Nothing is released, so no real chain has the old setting." The start-up step no longer copies the shared APR and cap into `LongParams` and no longer reads a stored three-field layout. The long cap comes only from the `LongParams` defaults (200%) unless root sets it. The removal of the old work-budget key and the position migration stay; the storage version stays 3, which still marks the position migration.

48. **Excess alpha restoration burned on every long / buying-long settlement (Karl / Jacob, 2026-12-10–11).** Karl's proposal, approved by Jacob on 2026-12-10 and re-confirmed 2026-12-11 for staging into `release-505`: cap cumulative alpha restoration to the pool — inclusive of linked escrow kept or sold for the debt, and of alpha already returned via interest payments — at the amount originally removed from the pool (`α_lift` for a borrow; the same lift figure is the coded cap for a buying long), and burn any excess. Applies to all four settlements: end date (expiry), voluntary closure, collateral exhaustion (default), and subnet deregistration. Live paths deposit the restored alpha then burn the excess from the pool's alpha reserve (`lending_burn_pool_alpha`) and emit `LongAlphaSqueezeBurned`. At deregistration the excess is excluded from the protocol-owned alpha counted in the pot split rather than burned from a live reserve; the same event still reports it. Interest sales are tracked in `LongInterestAlphaSold` for the cumulative count. `spec_version` stays 505.

49. **Long / buying-long deregistration simulates AMM repayment (Karl / Jacob, 2026-12-10–11).** Karl's proposal, approved by Jacob on 2026-12-10 and re-confirmed 2026-12-11. Against the frozen `ShortSettlePrice` / `ShortSettleAlpha` snapshot, each long sells (conceptually) `α_debt = min(ceil(L × α / (⌊α × p̄⌋ − L)), A)` of its collateral to repay `L`, or all of `A` when the pool cannot pay `L`. Remaining equity `A − α_debt` takes a pro-rata share of the pot alone (lifted TAO is no longer added into the share base; the simulated sale handles the debt). The holder keeps walk-away `L`. Post-June subnets count capped protocol-owned alpha (`α_lift + α_debt` after the excess-alpha cap of decision 48) in the denominator; pre-June subnets exclude it. Goal: waiting for removal does not beat closing just before removal. Replaces decision 23's share-on-`P+ΣL` then deduct-`L` rule for this settlement. Section 10's formulas above are superseded by this decision for the coded path. `spec_version` stays 505.
50. **Short interest uses opening TAO `P`, not live spot (2026-12-11).** Decided by Jacob on 2026-12-11 (`SPEC-v2.3.md`, update 49). Long interest and buying-long interest are unchanged: they still accrue on lifted TAO. Short auto-close is unchanged.

## 19. Open points for Jacob

These are the places the decisions left a gap. Each line is the simplest choice, already written into the sections above. Decision 35 (2026-12-04) settles the points that it names: points 1, 4, 9, 10, 14, 27 and 28. The other points are still the simplest choice, not a decision.

1. **What `X` counts (decisions 19 and 27).** `X` is the issuance, the chain's own count: `SubnetAlphaIn + SubnetAlphaOut` and the alpha in the swap's reservoir. `SubnetProtocolAlpha` is checked: it is already inside `SubnetAlphaOut`, because the protocol buys its alpha out of the pool. It is not added again.
2. **`max_short_share` in `X`.** Removed by decision 27: `X` has no room for the alpha that shorts mint.
3. **The emission in `X`.** Removed by decision 27: `X` has no emission term.
4. **The headroom `h`** has one rao for rounding and no swap fee (decision 28). The dumped pool holds `max(X − (A + α_lift), R_after)` alpha, and its TAO follows from the pool after the lift by the pool's invariant. If that pool holds no more TAO than `I_max`, no alpha covers the lift and the open is refused with `CoverageNotMet`.
5. **`dump_cover_bps`** has the bounds 0 to 100,000. Zero turns off the whole check, the headroom with it. A long then opens with any collateral, even none.
6. **Decisions 16 and 18 have no use left.** Decision 19 asked to keep the split-proof value and the lower-price value only where `sale(A)` is still used at an open. Nothing at an open uses it now. The utilisation `u` is not computed at an open: it is read at each accrual, on the live pool (decision 13 kept the rates as they were, and decision 18 kept charges on the live pool). So both valuations are removed. `LongCollateralTotal` stays for the split of the pot.
7. **`quote_open_long`** reports the lifted alpha and the alpha the cover asks for (the largest `u64` if no alpha covers the lift). The open needs `A + α_lift` to reach it.
8. **Default sizing.** `a*` is computed on the live pool with the lift still out (`sale` rounded down, `a*` rounded up so the simulated sale covers `D`). Then `α_lift` and `a*` are deposited together, and `L` is not returned. If the power that sizes `a*` does not fit, `a*` is all of the collateral, the same as a sale the pool cannot price. It is not 1 rao. The same overflow in the cover's interest headroom refuses the open (`CoverageNotMet`): the headroom is not priced as 1 rao. Decided by Jacob on 2026-12-04, the refuse-on-overflow rule.
9. **Expiry and a last charge in the same block.** The expiry settles the accrued interest once from `A`, by a sale, and then defaults the long. Decision 29 says that a check-up closes an expired position if it can, and charges the top rate if it cannot. For a long, the expiry queue ends every expired long by this default, in the block of its expiry or as soon as the budget allows, so a check-up does not see an expired long.
10. **Deregistration payment (decisions 17 and 23).** The collateral gets the share `⌊(P + ΣL) × A / N⌋`, once, and is not also paid as stake. `ΣL` is `LongLiftTotal`, the lifted TAO of all the subnet's longs, read once before any long is settled. No interest is charged (decision 31). The share is split: `min(L, share)` is deducted, the holder gets the rest. No new TAO is minted.
11. **The debt deducted at deregistration stays with the stakers (decisions 22 and 23).** No TAO moves for it: the holder has had the lifted TAO since the open. The share counts the lifted TAO as if it were in the pot, and the deduction takes the long's own lift out again. The cleanup's walk then splits what is left of the pot over the alpha it counted, plus the returned lifted alpha on a newer subnet (decision 45). The long's own collateral is not in that count. The alpha that is no stake gets its usual share.
12. **When the settlement runs (decision 22).** The share of a long needs the alpha the pot is split over. Mainnet's cleanup counts it in a walk of several blocks. So the cleanup calls lending when that count is done, before it pays any of the pot, and passes the count. Lending does no walk of its own. Between the dissolution flag and the call, the positions stay open; nothing can be opened or closed, and the interest of those blocks is never charged (decision 31).
13. **The holder of a long is paid by the settlement call, in TAO.** The decision allowed the other way: put the collateral back on the holder's stake and let the walk pay it. That way has no place to deduct the debt: the walk pays the whole share blocks later, and lending keeps no state until then. Paying the holder `max(0, share − D)` in the call gives the same share and deducts the debt exactly.
14. **The weight of the settlement is charged in full (decision 20).** `settlement_batch_size` and its hard maximum are removed. The weight is a line in the positions of the subnet, and the cleanup records all of it for the block that runs the call.
15. **`A` is unstaked from a hotkey the caller names**, and refunds of `A` go back to that same hotkey's stake.
16. **`α_lift = ⌊L × R / T⌋`.** Integer rounding can move the price by at most 1 rao of alpha at open.
17. **Close does not take a slippage bound.** The interest sale of a close has no price bound and no swap fee, as for every interest sale. The rest of a close is not a swap: it returns the stored lift amounts and takes `L` from the holder's free balance.
18. **Utilisation is read at each accrual**, not for every block. The base rate and the cap of every block count in full. See section 7.
19. **A close that the collateral cannot pay.** Removed by decision 25: a close of a long is never refused for its interest, and `CloseInsolvent` is not an error of a long. A close never defaults a position, as for shorts.
20. **The fee of an interest sale.** Removed by decision 28: an interest sale pays no swap fee.
21. **A sale the pool does not take.** Replaced by decision 25: the alpha of the sale goes into the pool all the same, and the interest counts as paid. Nothing stays accrued, a close is not refused, and an expiry counts no unpaid interest.
22. **Locked or bonded stake is not collateral.** Stake that a conviction lock or a miner collateral holds cannot leave, as for an unstake (`InsufficientStake`).
23. **The lifted alpha and the collateral are on the pallet's books**, counted in the alpha outside the pool. They are no account's stake and earn no emission.
24. **Interest at deregistration.** Removed by decision 31: the settlement charges no interest. `D` is the lifted TAO.
25. **`α_lift` at deregistration (superseded by decision 45 on newer subnets).** It is now in the denominator of the split and of the cleanup's walk where the count includes pool alpha, but gets no share. It remains excluded on legacy subnets.
26. **`LongSettledOnDissolution.price`** is the TAO one alpha got in the split, `(P + ΣL) / N`.
27. **The payments are never more than the pot (decision 23 did not state this).** The shares count the lifted TAO, and that TAO is not in the pot. When the share of every long covers its debt, the payments add up to at most the longs' part of the pot. When the share of one long is far below its debt, the payments of the other longs can add up to more than the pot holds. The settlement first paid each long at most what the pot still held, in the order it read the longs: a later long got less, or nothing. Decision 36 replaces that: every payment is scaled down by the same factor, in a second pass over the longs. Nothing can fail, and the stakers get only what the rounding leaves.
28. **A long whose share is below its debt (decision 23).** The holder is paid nothing and keeps the lifted TAO. The stakers take the gap, and the other longs do not: their shares still count the whole `ΣL`.

## 20. Buying long

There are two kinds of long. The first is the walk-away long of sections 1 to 19: the holder gets the lifted TAO. `btcli` calls it a **borrow** (`btcli lending borrow`). The second is the **buying long** (`btcli lending long`): the holder gets no TAO.

The holder locks alpha. The pool lifts TAO the same way a borrow does, and the same call spends that TAO buying alpha from the same pool. The bought alpha is locked with the holder's alpha. The holder never receives the TAO. A buying long gains alpha when the price rises and loses alpha when it falls.

Each kind is gated by sudo, with a switch of its own. The switch of the buying long is `IsBuyLongingEnabled`, off at genesis and after the first upgrade. Shorts, borrows and buying longs are gated separately.

Chain calls: `open_buy_long(netuid, lifted_tao, collateral_alpha, hotkey, min_alpha_out)`, `close_buy_long(netuid)`, `set_is_buy_longing_enabled(enabled)`. The borrow calls stay `open_long` and `close_long`.

Everything that section 20 does not name is as for a borrow: the checks of an open and their order (section 3), the dump cover (section 4), the lift cap (section 5), the interest (section 7), the default (section 8), the duration and the expiry (section 9), the deregistration settlement (section 10) and the coldkey swap (section 11).

Events: `IsBuyLongingEnabledSet`, `BuyLongOpened`, `BuyLongClosed`, `BuyLongDefaulted`, `BuyLongExpired`. The interest and the deregistration settlement use the events of a borrow, `LongInterestCharged` and `LongSettledOnDissolution`. Errors: `BuyLongingDisabled`, and `CloseInsolvent` for a close the locked alpha cannot pay. Storage: `IsBuyLongingEnabled`, `BuyLongPositions`. Runtime API: `buy_long_position`, `buy_longs_of`, `quote_open_buy_long`, `quote_close_buy_long`; `long_params` also reports the switch.

**Every fill-in of the pallet is listed here, in one numbered list.** Each one is a design point that the decisions did not state. Each awaits Jacob.

Fill-ins of the buying long:

1. **Cover (FILL-IN 1).** The dump cover is applied to the alpha the holder puts up. The bought alpha does not count toward that minimum. Why: the bought alpha comes out of the pool, so it cannot also be what makes the pool whole.
2. **Lift cap (FILL-IN 2).** Borrows and buying longs share `LongLiftTotal`, `max_long_share_bps` and the 10 TAO minimum. Why: both take the same TAO out of the same pool.
3. **Interest (FILL-IN 3).** Same rate, same charge interval, same check-ups as a borrow. Interest is paid by selling locked alpha, with no swap fee, and the TAO is burned. The event is `LongInterestCharged`.
4. **Close (FILL-IN 4, changed by FILL-IN 14).** The chain sells locked alpha, with no swap fee, to put the lifted TAO back into the pool, and returns the remaining alpha to the holder's stake on the same hotkey. No TAO is taken from the wallet. The short buy-back's safety margin is not applied to this sale. When the close is refused is FILL-IN 14.
5. **End date and default (FILL-IN 5).** Same duration as a borrow. A default keeps the alpha whose sale would pay the lifted TAO and returns the rest to the stake. The lifted TAO is not taken from the holder, because the holder never received it.
6. **Price protection (FILL-IN 6).** `open_buy_long` takes `min_alpha_out`. The call is refused with `SlippageExceeded` if the buy returns less.
7. **Same-block order and dissolution (FILL-IN 7; the order is restated by FILL-IN 32).** Buying longs were after borrows in the expiry queue. Since decision 40 the two kinds share one lane of end windows and end in the order of their sets and tickets. At dissolution the share uses the same formula as a borrow, and the lifted TAO is deducted from the share even though the holder never received it. The event is `LongSettledOnDissolution`.
8. **Open fee (FILL-IN 8).** The alpha buy pays the normal swap fee, like a holder's own trade. It is not fee-free.

Fill-ins of both sides of the pallet:

9. **The start-up step writes only what is missing (FILL-IN 9).** The start-up step runs at every runtime upgrade. Missing switches and parameter groups are initialized; existing values are not reset. There is no long-layout migration: it was cut (decision 47), and a missing `LongParams` gets the long defaults. The step removes the obsolete work-budget key, runs the lift-funded-short position migration and stores version 3. A test runs the step twice with changed settings, switches on and open positions, and compares every stored key and value.

10. **Where the start-of-block pool comes from (FILL-IN 10).** The block hook of the pallet records the pool TAO, the pool alpha and the spot price of every live subnet, first thing in every block. That is after the chain's own block step (emission), before any extrinsic and before lending's own trades of the block. The checks of an open read the record of their own block and no other.
    * Why the hook and not "at the first use in a block": a pump can be the extrinsic before the open, so the first use comes after it.
    * The record is made only while a switch of the pallet is on. A chain with every switch off pays three storage reads a block. With a switch on it pays about 8 reads and 1 write for each subnet.
    * In the block in which the first switch is turned on there is no record. No position opens in that block. The open is refused with the "disabled" error of its side. Positions open from the next block. Why: a record made by the switch call itself could be a pumped pool.
    * A subnet being dissolved gets no record, and its record is removed with its other lending books.
    * The weight of the record is the database weight of its reads and writes. It is not a measurement.
11. **The cap of the shorts on the start-of-block pool (FILL-IN 11).** The cap was `ShortProceedsTotal + P_new ≤ share × T_after`, with `T_after` the live pool TAO after the short's own sale. It is now the pool TAO of the start of the block less `P_new`. Why: it keeps "after its own sale" and reads nothing live. Two shorts of one block are both counted in `ShortProceedsTotal`, and each is held to the same start-of-block pool.
12. **A quote reads the pool as it is (FILL-IN 12).** `quote_open_short`, `quote_open_long` and `quote_open_buy_long` read the pool as it is when the quote runs. Why: a quote runs on the state at the end of a block. The open runs in the next block, whose start is that state plus one emission step. The record of the block the quote runs in is one block older.

13. **Longs: the live pool is checked as well (FILL-IN 13).** Decision 37 is the rule: the lift cap and the dump cover of an open, of a borrow and of a buying long, read the pool of the start of the block. That part is decided and is not a fill-in. The fill-in is one more check: the open must also pass the same cap and the same cover on the live pool.
    * Why: the pool of the start of the block stops a pump of the same block. It does not stop a dump of the same block. A dump makes the live pool smaller than the pool of the start of the block. A lift sized on the larger pool then comes out of the smaller one. The dump cover is sized for a dump after the open (section 13), not before it. Worked example on a constant-product pool of 50,000 TAO and 500,000 alpha, with 1,400,000 alpha outside it, at the 1% cap: a holder of that alpha sells 1,365,000 of it, lifts 495 TAO in the same block and never repays. By the pool formula, with no fees, it ends with about 250 TAO more than a plain sale of all its alpha pays, and the pool with as much less. With the live pool checked as well, the cap refuses that lift (it is 3.7% of the dumped pool).
    * For a pump the pool of the start of the block is the stricter one, so the live check changes nothing. For a dump the live pool is the stricter one, as it was before the start-of-block read.
    * The live check can only refuse an open that decision 37 alone would allow. It never allows one that decision 37 refuses.
    * The lift itself takes alpha in the ratio of the live pool, so the price does not move.
    * `X`, the alpha supply, and the pool's weights are read live. A trade does not change them.
    * The other choice is to drop the live check and read the pool of the start of the block alone. It is a smaller rule, and it leaves the dump order open.
14. **Buying long: when a close is refused (FILL-IN 14, changes FILL-IN 4).** FILL-IN 4 refused a close whose sale paid less than the lifted TAO, with no margin. A test of 1,384 sales on random pools found 50 sales that paid 1 rao less than the lifted TAO, by the rounding of the pool formula. Such a close was refused although the locked alpha was worth far more. Now:
    * the close is refused with `CloseInsolvent` when all the locked alpha would sell for less than the lifted TAO, by the swap's own simulation, or when the pool takes only a part of the sale;
    * otherwise the chain sells the alpha the pool formula gives for the lifted TAO, rounded up, in one sale, and the sale counts as paying the lifted TAO. A miss of a few rao still counts as paid. This is the rule Jacob approved for the interest sale and the default of a long (point 29);
    * the TAO the sale paid goes back into the pool.
    * The other choices are a safety margin on the sale, as for the short buy-back, or a second sale.
15. **Buying long: the views (FILL-IN 15).** `quote_open_buy_long` runs the lift and the buy and rolls them back, with the pallet's own account as the holder, and reports the lifted alpha, the alpha the cover asks for and the alpha the buy returns. `quote_close_buy_long` runs the close and rolls it back. `buy_long_position` and `buy_longs_of` report a buying long in the shape of a borrow: `collateral` is the holder's alpha and the bought alpha, less the alpha sold for interest. `long_params` reports both switches.
16. **Buying long: `btcli` (FILL-IN 16).** `btcli lending borrow` is the walk-away long and `btcli lending long` is the buying long.
    * `btcli lending long open --netuid N --hotkey HK` takes `--alpha` (the alpha to lock; the command borrows the most TAO the cover and the cap allow) or `--tao` (the TAO to borrow; the command locks the least alpha the cover needs), as `borrow open` does.
    * It sets `min_alpha_out` to the alpha the quote says the buy returns, less `--rate-tolerance` (5% unless set), the tolerance the staking and short commands use.
    * It keeps the cushion of FILL-IN 22 on the collateral, and takes `--collateral`.
    * `btcli lending long close --netuid N` takes no price bound: the chain call has none.
    * Both commands go through the MEV shield unless told not to, as the short commands do.
    * `btcli lending set-buy-longing-enabled` is the sudo switch. `btcli lending positions`, `show`, `market` and `params` name the two kinds `borrow` and `long`.
17. **Buying long: one per coldkey per subnet (FILL-IN 17).** A coldkey may hold one buying long on a subnet, next to at most one borrow and one short. All count towards the limit of 32 positions.
18. **Buying long: weights (FILL-IN 18).** The weights of `open_buy_long`, `close_buy_long` and `set_is_buy_longing_enabled` are sums of measured weights of the borrow and the short. They are not measured themselves. A reference measurement should replace them.

19. **The even split of a short pot (FILL-IN 19).** Decision 36 spreads the shortfall evenly, in proportion. The parts that were not stated:
    * **Who shares it.** Every long of the subnet that is owed something out of the pot, of both kinds. A long whose share is below its debt is owed nothing, as before. The stakers were paid after the longs before this change, and still are: when the pot cannot pay the longs, the stakers get only what the rounding leaves.
    * **The factor.** What the pot can pay, over what all the longs are owed. What the pot can pay is the pot (`SubnetTAO`), and no more than the subnet account can pay and stay alive. It is read once, before the first payment.
    * **Rounding.** Each payment is `⌊owed × payable / owed in all⌋`: rounded down. The payments then add up to at most what the pot can pay. The rao the rounding leaves, fewer than the number of longs, stay in the pot, and the cleanup pays them to the stakers with the rest of the pot. Why down: a payment rounded up could ask the pot for more than it holds.
    * **When the pot can pay.** Every long is paid in full, to the rao, as before.
    * The settlement reads the longs once and walks them twice in memory. It reads no more storage than before.

20. **The bound of the rate cap (FILL-IN 20).** `set_lending_params` accepts `rate_cap_bps` from `apr_bps` to **10,000,000** (100,000% a year), and refuses a value outside with `InvalidParams`. Decision 33 set that number when the rate delay was removed; it is kept, and it is a fill-in because no decision names it as a safety bound. Why this number: at the highest cap and the longest life (2,628,000 blocks) the most interest a position can owe is 1,000 times its size. That fits the chain's amounts for every lift up to 18,000,000 TAO. A larger lift at those settings does not fit, and its open is refused. A higher bound would only move that line down.
21. **An amount that does not fit (FILL-IN 21).** Jacob decided the rule on 2026-12-04: a computation of interest, headroom or cover that overflows refuses the open, or takes the path that is safe for the pool, and never reads as zero. What was left, and how each is handled:
    * **The dump cover.** Its three powers (the lifted share, the dumped pool, the interest headroom) come from the pool's own function. Each now reports an overflow as "no value", and the open is refused with `CoverageNotMet`. Before, the first two returned zero on an overflow, which the cover happened to read on the safe side.
    * **The price of a buy-back.** The power of the pool formula reports an overflow as "no value": a holder's close is refused with `SlippageExceeded`, and a default buys what its proceeds can, as when the pool cannot sell the alpha.
    * **The interest of a short far under water.** The sum the `base × u` branch reads carries the square of the price, and it stops at its top at a spot price above about 2^52 TAO per alpha. A window read from a sum at its top was too low, down to zero, and the short then paid the base rate. Such a window is now read as "above every cap": the short pays the rate cap.
    * **Everything else was already safe**: the most interest at the cap, the cover of a short, the lifted alpha and the margin of a buy-back refuse; the accruals stop at the largest amount, which takes all the collateral; the rate that does not fit is the cap; the staker yield that does not fit is the largest, so the base rate is the cap.

22. **`btcli`: a cushion on the collateral of an open (FILL-IN 22).** Jacob decided on 2026-12-05, on audit finding M5, to fix this in the SDK and `btcli` only, with no change of a chain rule. The commands locked exactly the least collateral of the quote, so a small move of the pool between the quote and the open failed the open with `CoverageNotMet`.
    * **Shorts** (as decided): the command locks `ceil(cover × (1 + tol)) − min_tao_out`, with `tol` the `--rate-tolerance` and `min_tao_out` the price bound it already sends. The open then meets the cover when the price is up to `tol` above the quote and the sale pays as little as the price bound allows.
    * **Longs, both kinds. The choice: the cushion is on the alpha that is locked.** The alpha locked is at least `(1 + tol)` times the least alpha the cover needs now. Of the two ways the decision named, each fits one way of naming the size, so the command uses both:
        * with `--tao` the loan is given: the command locks `ceil(least × (1 + tol))`;
        * with `--alpha` the alpha is given: the command borrows the largest amount that `alpha / (1 + tol)` covers, and locks all of the alpha.
    * A borrow had no tolerance option. It gets `--rate-tolerance` (5% unless set), the name the other commands use. For a buying long the same option is also the price bound of its buy.
    * **`--collateral`** sets the amount to lock, on `short open`, `borrow open` and `long open`. The command then adds no cushion. On the two long commands it goes with `--tao` only: `--alpha` already names the alpha to lock. An amount below what the cover needs now is stopped before the signature.
    * The cushion is for the cover only. The lift cap and the cap of the shorts have none: an open sized at the room of the cap can still fail on a move against it.
    * Tests model the chain's checks of an open: a move of the pool inside the tolerance passes with the cushion and fails with the bare minimum, and a move outside the tolerance still fails.

23. **No hotkey can take the collateral: the long is not ended (FILL-IN 23).** Decision 38 says to refuse rather than strand the alpha when the owner hotkey of the subnet cannot be used either. How the chain refuses:
    * **A close** (`close_long`, `close_buy_long`) is refused with `HotKeyAccountNotExists`, and changes nothing. The long stays open.
    * **An expiry** is refused: nothing of it is kept, not its interest sale either. The event `CollateralReturnRefused { who, netuid, hotkey }` reports it. The long stays open and leaves the expiry index. It keeps paying interest on its own grid, and the chain tries the default again at each of its scheduled charges. The holder can close it once a hotkey can take the collateral.
    * **A default that refunds nothing** has nothing to return and is never refused: a scheduled charge that leaves the long no collateral ends it as before.
    * **A dissolution** pays a long in TAO and returns no alpha, so it is not affected.
    * Why: the alpha stays where it is, on the books of the position, and no new storage is needed. The other choices are a record of alpha that waits for a claim (new storage and a new call), or the alpha put into the pool (a loss for the holder).
    * What it costs: such a long can live past its maximum duration. It still pays interest, and the pool gets the alpha of its default when the default goes through.
24. **When a hotkey can take the collateral (FILL-IN 24).** Decision 38 says "a usable stake position". The code reads it as two conditions:
    * the hotkey is a hotkey account (its `Owner` row exists), so the stake can be unstaked and moved;
    * the holder's list of staking hotkeys has the hotkey, or may get it by the rule of a deposit by a third party (`ensure_third_party_staking_hotkeys_can_grow`): the holder has not opted out of new staking hotkeys, and the list is below that rule's limit.
    * The hotkey of the open is on the list for as long as the long is open (decision 39), so the second condition matters for the owner hotkey only. A holder that has opted out of new staking hotkeys, and that has no stake on the owner hotkey, does not get the owner hotkey on its list: the long is not ended (FILL-IN 23) until the holder allows new staking hotkeys or stakes on the owner hotkey itself. Why: the opt-out is the holder's own rule, and audit finding L2 is about a hotkey that lands on such a list.
    * The order: the hotkey of the open; the same hotkey made the holder's again if a hotkey swap retired it (decision 24, kept); the owner hotkey of the subnet.
25. **How the hotkey stays on the list, and when it leaves (FILL-IN 25).** The parts of decision 39 that were not stated:
    * Taking the collateral no longer removes the hotkey from the list. The staking code drops an unused hotkey from a list in one place, and that place now also asks lending whether an open long of the coldkey uses the hotkey (`LendingInterface::uses_staking_hotkey`). So an unstake of the holder's other stake on the hotkey does not remove it either.
    * A hotkey swap of the validator moves the holder's stake to the new hotkey and puts the new hotkey on the holder's list, as before. The old hotkey stays on the list while a long of the holder uses it: the long does not follow the swap.
    * When a long ends (a close, a default, an expiry or a dissolution settlement) the chain removes its record first and then drops the hotkey from the list, if no stake of the holder is left on it and no other open long of the holder uses it.
    * A coldkey swap moves the long and the list together, as it moves every staking hotkey.
    * The cost is one read of the holder's list of positions, and one read for each long on it, wherever the staking code drops an unused hotkey. The measured weights of those calls and of the lending calls were not measured again.
    * Two events are new: `CollateralReturnedToOwnerHotkey` and `CollateralReturnRefused`. No error is new: a refused close reports `HotKeyAccountNotExists` of pallet-subtensor.

Fill-ins of the random schedule (decision 40; `SPEC-v2.3.md` update 34). Words: a **window** is the run of blocks in which a position fires once. A position's **ticket** is its place on a circle of 2^64 places for one window. A block's **draw** is the place its parent hash points at. An **arc** is the part of the circle that fires at a block: one part in the blocks the window has left.

26. **How the hash is mixed (FILL-IN 26).** Jacob said: the hash of the parent block, mixed with the position's id and the window. On 2026-12-10 he chose the simple form: mix the previous block hash into the ticket itself (`SPEC-v2.3.md` update 43).
    * The ticket of a position is the first eight bytes of `blake2_256("lending/ticket", lane, window, side, netuid, holder, parent_hash)`, with `parent_hash` the parent of the block in which the entry is scheduled. The lane says which window it is: a charge window, or an end window of a short or of a long.
    * The draw of a block is the first eight bytes of the hash of its parent block.
    * The position fires if `(ticket − draw) mod 2^64 < floor((2^64 − 1) / blocks left)`. At the last block of a window it fires whatever the hash.
    * Why not one hash of all three for each position in each block: that is one storage read per open position per block, and the count of positions has no hard limit. With tickets, the positions of a window are stored in the order of their tickets, the positions that fire are on one arc, and the hook reads only those. Each position still fires with probability one in the blocks left, at a block no one knows before it.
    * What it costs. The ticket of a position for a window is public: it says where the position stands and nothing about its block. Two positions whose tickets are close fire in the same block more often than chance. One draw serves every window of a block, so a charge and an end in the same block are not independent.
    * The probability is exact to one part in 2^64 of the circle.
27. **The charge windows are the same for every position (FILL-IN 27).** Window `n` is the blocks `n × charge_interval_blocks` to `(n + 1) × charge_interval_blocks − 1`, counted from block zero. Why: the positions of one arc must count the same blocks left, so they must share the last block of their window. A window of each position's own, from its opening block, would put every position in a window by itself, and the hook would read them all.
28. **A position opened in the middle of a window (FILL-IN 28).** It is first charged in the next window, and after any charge the next one is in the next window. So one rule covers both, and no window has two charges of one position.
    * The first charge is between 1 and `2 × interval − 1` blocks after the open, and two charges are that far apart at the most. On average they are one interval apart. The interest does not change: it accrues per block.
    * The other choice is to let a new position take part in the rest of the window it is opened in. Then a position opened in the last blocks of a window is charged within those blocks, for a few rao.
29. **How the end window is cut (FILL-IN 29).** Jacob said: day 8, the next day of blocks, is the window, and the position is always closed by the end of day 8.
    * The window of a position starts exactly at `opened_at + duration`. Nothing ends it earlier.
    * Positions opened in the same 600 blocks, counted from block zero, are one **set** and share the last block of their window: `set × 600 + duration + 7,199`. That is the last block of day 8 of a position opened in the first block of the set.
    * So the window of a position is its day 8, cut short at its end by `opened_at mod 600` blocks: between 6,601 and 7,200 blocks. It never ends after day 8.
    * Why: as for the charges, the positions of one arc must share the last block of their window. With a window of each position's own, the hook would read every position that is in its day 8, in every block.
    * `7,200` (the length of the window) and `600` (the size of a set) are constants of the pallet, not parameters. A smaller set makes the windows more even and gives the hook more sets to visit: at most 13 of each end lane in a block with 600. (Since decision 41 the hook visits every set whose positions fire; the 13 is the count of sets open in day 8, not a limit.)
    * A position of a set whose own window has not started is not ended when its ticket is on the arc: the hook reads it and leaves it.
30. **A change of a duration or of the interval (FILL-IN 30).**
    * The durations are read when the hook runs, as before this decision. Raising one moves the end windows of open positions later. Lowering one moves them earlier. A window that has ended with positions left in it is taken whole in the next block, the oldest set first (decision 41; it was "within the budget"). Those positions end at blocks that can be computed: a cut of a duration is a root call that everyone sees.
    * A charge keeps the last block of its window when the interval changes. It is in play from the first block of the window, on the windows in force now, that holds that last block, and fires at a random block from there to that last block. Its next charge is on the new windows.
31. **The per-block budgets as the guard of a block (FILL-IN 31). Superseded by decision 41 (2026-12-05): there is no per-block budget, and every position on an arc fires in its block. The text below is kept as the record of the earlier rule and of the attack that led to the decision.** Jacob said: keep `max_charges_per_block` as the overflow guard; extra charges roll to the next block. `max_expiries_per_block` guards the ends in the same way.
    * The positions on an arc are taken in the order of the arc, up to the budget.
    * **A position on an arc that the budget did not reach does not fire in that block. It stays in its window, and the coin of every later block applies to it as before.** It is not put first in the next block.
    * Why not "first in the next block": that block would be known one block ahead, which is what the decision is against. It could also be arranged. The ticket of a position can be worked out before it is opened, so a trader can open as many positions as the budget, with tickets that stand just before the ticket of a victim. When the victim's coin fires, those positions are on the arc before it and use up the budget, and the victim would be known to fire in the next block. With the rule above the victim is only made to wait for a later random block, and the trader learns nothing.
    * At the last block of a window every position that is left fires. Those the budget does not reach there are in a window that has ended: they are taken first in the next blocks, within the budget. This is where extra charges roll to the next block. It needs more positions than the budget still waiting at the last block of their window: each one waits that long with a chance of one in the length of the window.
    * The expected count of charges in a block is the open positions divided by 1,800. The launch budgets are 32 charges and 16 ends a block.
32. **The order inside a block (FILL-IN 32).** The order is kept by decision 41; with no budget it decides only which runs first, not which runs. The ends run before the charges, as before. The ends are one queue across shorts and longs (decision 30): the oldest set of opening blocks first, of one set the shorts first, and of one set and one side in the order of the tickets. Decision 30 said "oldest `opened_at` first": inside a set of 600 blocks that order is now the order of the tickets, which no one chooses. The charges run in the order of their windows, and of one window in the order of the tickets, shorts and longs together.
33. **A retry and the random end (FILL-IN 33).** A short the chain could not close in its end window is overdue and has no end to come. A long whose end was refused (FILL-IN 23) has none either. Each is tried again at each of its charges, which are at random blocks. The first retry is at the next charge: it is no longer in the block of the failed end, as it was with the launch settings when both were on one grid.
34. **How longs follow the rule (FILL-IN 34).** Jacob named the full close of a short. For a long of either kind the end by the chain is its default (section 8), at a random block of day 8, by the same helper. Borrows and buying longs have the same duration and share one lane of end windows; shorts have their own. The charges of shorts and of longs of both kinds share one lane of charge windows.
35. **The names (FILL-IN 35).**
    * Storage: `Schedule` replaces `Due`, `NextDue` and `Expiries`. The stored field `charge_at` of a position is now `charge_by`: the last block of the window of its next charge. There is no migration: no live chain has the pallet.
    * Views: a position view reports `ends_from` and `ends_by`, the first and the last block of its end window, in place of `expires_at`.
    * SDK and `btcli`: the reads report `charge_by`, `ends_from` and `ends_by`. `btcli lending positions` and `show` say that a charge is at a random block by `charge_by`, and that the chain ends the position at a random block between `ends_from` and `ends_by`.
36. **The weights (FILL-IN 36). Its budget parts are superseded by decision 41: the bound of `(budget + 1 + 96)` reads, the limit of 32 windows and the 8.89% and 6.58% figures no longer hold. The weight is counted after the work (FILL-IN 40).**
    * The measured weights of a charge and of an end are not measured again. A charge still removes one schedule entry and writes one; an end still removes one.
    * The reads of the walk that finds the positions that fire are counted at the database weight, one for each key read. A block with nothing to do reads three keys. The most a block can read is `(budget + 1 + 96)` for the charges and twice `(budget + 1 + 96)` for the ends: 355 keys at the launch budgets. The hook visits at most 32 windows of a lane in a block.
    * The benchmark of the old bucket scan, `collect_due_buckets`, is removed with the scan. The benchmarks of the charges and of the ends run at the last block of a window, where every position fires.
    * With every budget at its hard maximum the hook weighs 355.6 ms, 8.89% of the block (it was 8.71%). At the launch budgets: 263.2 ms, 6.58%.
    * A reference measurement should replace all of these.
37. **No bound on the work of a block (FILL-IN 37), awaiting Jacob.** With no budget nothing limits in advance how many charges and ends run in one block. Expected work is the open positions divided by 1,800 charges and the positions in day 8 divided by about 7,200 ends a block. Two cases are heavy:
    * Tickets that are close fire together. A trader who works out tickets can put K positions on one arc, and they all run in one block. Each costs the trader a full position (at least `min_notional` and its fees and interest), so a block of K items costs K positions.
    * A root cut of a duration or of the interval puts every position whose window has ended into the next block.
    * At the weights in force now, one charge is about 2.9 ms of ref time, the end of a short 2.8 ms and the end of a long 5.2 ms. A 4 s block holds about 1,350 charges, 1,400 ends of shorts or 750 ends of longs alone. 257 ends of shorts in one block weigh 711.8 ms, 17.8% of the block. These come from the generated weights, not from a new measurement.
    * The hook declares the weight it used, so the block producer sees it, but `on_initialize` is mandatory work and can go past the block's weight limit. No limit and no spreading is added; Jacob's decision is taken as accepting this. The choice open to Jacob: a hard cap on the whole hook that only a block far above any honest load would reach, or a rule that root cuts take effect gradually.
38. **Removing the stored budget and the call (FILL-IN 38), awaiting Jacob.** The simplest safe migration: the start-up step of every runtime upgrade deletes the raw key of `WorkBudgetsStore` (one write; deleting a missing key changes nothing, so it can run twice). The try-runtime check asserts the key is gone. Call index 13 is left unused rather than given to another call, so an old transaction that names it fails to decode instead of doing something else. The `params` view loses its `budgets` field, which changes the runtime API type; the SDK is regenerated.
39. **The walk has no window limit (FILL-IN 39), awaiting Jacob.** `MAX_WINDOWS_PER_BLOCK` (32) is removed: with no budget it would have been a budget by another name. The walk visits windows oldest first and stops at the first that is not yet in play, so the windows it visits are those in play plus those that have ended with positions left. It reads at most 1 key plus 3 for each window visited plus one for each entry it takes.
40. **The weight is counted from what ran (FILL-IN 40), awaiting Jacob.** The hook returns, after the work, the fixed part (the idle step, the start of the block, the step of the debt indexes) plus the measured weight of each kind of charge and end times the count that ran, plus the reads of the walk at the database weight. The benchmarks keep measuring up to 64 charges and 16 ends; beyond that the weight is extrapolated as a line. No node benchmark was run: the generated weights still count one read of the removed `WorkBudgetsStore`, which over-counts by one read until the weights are measured again.
41. **The order and the last block (FILL-IN 41), awaiting Jacob.** Kept as before: at the last block of a window every position left fires; a window that has ended is taken whole in the next block, the oldest first; the ends run before the charges in the order of FILL-IN 32.
42. **The SDK and `btcli` (FILL-IN 42), awaiting Jacob.** The intent `SetLendingWorkBudgets`, the command `btcli lending set-work-budgets` and the work-budget lines of `btcli lending params` are removed, with the generated bindings and docs.

Fill-ins of the wide bounds and of the burned interest (decisions 42 and 43).

43. **The upper bound of `max_short_share_bps` (FILL-IN 43), awaiting Jacob.** 4,294,967,295 bps: the largest value of the field's type, and no hard bound.
    * The cap is `ShortProceedsTotal ≤ share × T`, with `T` the TAO the pool has left. A share of `s` lets the shorts take `s / (1 + s)` of the TAO the pool would hold with no short. So 100% is not "no cap": it stops the shorts at half. At the largest value the cap would bind only when the shorts hold 429,497 times what the pool has left.
    * Why no hard bound: a short takes TAO by a sale. The price falls as it goes, the cover asks for collateral and proceeds of four times the size, the TAO stays locked in custody, and the mint stops at the alpha supply cap. Taking nine tenths of a pool's TAO takes a sale that lowers the price a hundred times.
    * A test opens shorts that hold more than ten times the TAO the pool has left.
44. **The upper bound of `max_long_share_bps` (FILL-IN 44), awaiting Jacob.** 90,000 bps (900%): a hard safety bound. Section 5 has the reason. The pool keeps at least `1 / (1 + 9)`, a tenth, of the TAO and of the alpha it would hold with no long.
    * The number is a choice. 190,000 bps would keep a twentieth, 990,000 a hundredth. A tenth leaves a pool that still trades with ten times the slippage. The bound is one constant, `MAX_LONG_SHARE_BPS`.
    * With the dump cover on, the cover stops a large lift long before this bound: a lift of half of an even pool asks for three quarters of the subnet's alpha. The bound is for a chain where root has lowered or turned off the cover.
    * A test lifts nine tenths of a pool with the cover off, is refused one rao more, and checks that the pool still trades.
45. **The upper bound of both durations (FILL-IN 45), awaiting Jacob.** 4,294,967,295 blocks: the largest value of the field's type, about 1,630 years. It means never.
    * A position under it has an end scheduled that never starts. Root can still end it by a cut of the duration, and the holder by a close. Charges and defaults run as before.
    * For a long the largest value has a second effect. `I_max` of 1,630 years is 3,268 times the lifted TAO at a rate cap of 200%, and 294 times at the launch flat 18% cap. A long must lock the alpha whose sale pays that on the dumped pool. If the dumped pool holds less TAO than `I_max`, the open is refused with `CoverageNotMet`. So in practice no long opens while the dump cover is on. The longest duration at which a long can open depends on the rate cap, on the pool and on the size of the long.
    * **Not changed, and to decide:** the headroom counts `max_long_duration_blocks` blocks. Since decision 40 a long can live up to one day more, its end window, and that day is not in the headroom: at the launch values the headroom is seven eighths of the most interest a long can owe. Counting `max_long_duration_blocks + 7,200` is a one-line change, and it raises the collateral of every open of a long a little.
46. **What follows from the burned interest (FILL-IN 46), awaiting Jacob.**
    * The event `InterestCharged` has no field `alpha_burned` any more: no alpha is burned, and a field that is always zero says nothing. `tao` is the interest burned.
    * The measured weights of a charge, of a close and of the chain's close of a short were measured with the interest buy. They are not measured again. They are too high now, which is the safe side.
    * The adapter function `lending_buy_and_burn` stays: the buy-back of a close and of a default use it.

47. **The formula of the short's burn (FILL-IN 47), awaiting Jacob.** `burned = min(max(0, cost − P), SubnetTAO)`, read after the close has put `cost` and `L` into the pool. `cost` is the TAO the buy-back paid, the margin included. `P` is the stored proceeds: the TAO the open's sale paid into custody, after the open's swap fee, and after any write-down of a custody shortfall. `L` is never in the gain: it goes back in full. The TAO the open's swap fee took from the pool for the block author is not counted as taken out, so the pool ends a little below its level before the open, by that fee.
48. **Rounding of the short's burn (FILL-IN 48), awaiting Jacob.** There is no rounding of its own: `cost` and `P` are whole rao. The margin and the rounding up of the buy-back count in `cost`, so they are burned too, and a chain end at a flat price burns them and the open's swap fee (`SPEC-v2.3.md`, update 39).
49. **Minted shorts (FILL-IN 49), awaiting Jacob.** The same rule. A minted short took `P` out of the pool at its open and puts `cost` back at its end, the same gain as a lift-funded short; its bought alpha is still burned in full. Jacob's proposal names the TAO the short took out, which both kinds take.
50. **The short's event (FILL-IN 50), awaiting Jacob.** `ShortSqueezeBurned { who, netuid, tao }`, a new last variant of the pallet's events. It comes after `ShortLiftReturned` and before `ShortExpired`, and only when `tao > 0`. `ShortExpired` and its fields do not change.
51. **How the short's burn leaves issuance (FILL-IN 51), awaiting Jacob.** The TAO is withdrawn from the subnet account with the pallet's own burn, the one interest uses, and leaves total issuance (`TotalIssuance` falls by it). The subnet account can fall to zero for it: the burn uses the same best-effort, expendable withdrawal as interest.
52. **How the short's burn is taken from the pool (FILL-IN 52), awaiting Jacob.** `SubnetTAO` and `TotalStake` fall by the TAO burned, with no alpha out: the reverse of the deposit of a lift's TAO (`lending_withdraw_tao` in pallet-subtensor). It runs after the buy-back and the return of `L`, so the price the holder pays is not changed by it. The pool ends at the price of a pool that had put back only `L + P`.
53. **The short's weights (FILL-IN 53), awaiting Jacob.** No weight was measured again. The chain's close of a short now also writes the subnet account, `TotalIssuance`, `SubnetTAO`, `TotalStake` and an event. The measured weight of an end did not include those writes, so it is not known to be an over-estimate; the benchmarks must be run again on the reference machine.
54. **The overdue retry of a short (FILL-IN 54), awaiting Jacob.** A retry is the chain's close, so the same rule applies, with the same `P`: the charges at the rate cap before the retry take interest from `C` and do not change `P`. A retry that fails burns nothing.

The points below continue section 19. They are not buying-long fill-ins.

29. **A missed interest sale (2026-12-04).** The alpha an interest sale or a default sells is the pool formula rounded up, with no search. Approved by Jacob on 2026-12-04: if that sale misses the TAO it was meant to raise, the miss still counts as paid and there is no second sale. The alpha offered goes into the pool. The short buy-back does not use this rule. It pays a safety margin and refuses a short fill (`SPEC-v2.3.md`, update 29).
30. **A stable subnet (superseded 2026-12-08 UTC).** `SubnetMechanism == 0` is refused by every open kind and open quote with `StableSubnetNotAllowed`. The former one-for-one `dump_cover` branch is unreachable and has been removed. No test exclusively exercised that branch, so none was deleted for this change.
31. **`quote_close_long` does not look at the free balance (2026-12-04).** The quote reports the interest, the TAO to repay and the collateral that would come back even when the borrower has spent the borrowed TAO. The close extrinsic still refuses that call with `InsufficientBalance`.
