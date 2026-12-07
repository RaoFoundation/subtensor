---
title: "Longs (team TAO raise): spec"
description: "Normative specification of the longs of the lending pallet: the lift, the alpha collateral and its dump cover, the lift cap, interest paid by a sale of collateral, default and deregistration settlement."
---

# Longs (team TAO raise): spec

Status: design decided by Jacob on 2026-12-02 UTC. This is a companion to `SPEC-v2.3.md` (shorts). Longs ship in the same runtime upgrade as shorts (scope change of 2026-12-02 12:58 UTC). Each side has its own sudo switch, and both switches start off. Longs change one thing in v2.3: neither side has a top-up (design change of 2026-12-02 14:14 UTC). The cover of a long counts alpha: the dump cover of section 4 (decision 19). The dissolution settlement of both sides runs in pages, one page a block (decision 43, which replaces the one call of decision 20). The decisions of 2026-12-03 UTC (decisions 24 to 34 of section 18) are applied in the text. Decision 35 (2026-12-04 UTC) keeps the choices that it names as they are coded. Section 20 specifies the second kind of long, the buying long, and lists every fill-in that awaits Jacob.

All times are in blocks (12 s each, 7,200 a day). All amounts are in rao (1 TAO = 10^9 rao). "Sudo" means a root-origin call.

## 1. What a long is

A long lets an account raise TAO from a subnet's pool without lowering the price. The intended use is a subnet team raising capital from its own pool. Anyone may open.

* At open the holder locks alpha collateral `A`, taken from their stake. `A` is fixed at open: there is no top-up and no withdrawal.
* The chain **lifts** `L` TAO and a matching amount of alpha `α_lift` out of the pool, so the price does not move and the pool gets thinner. `α_lift` is held on the pallet's books.
* The holder receives `L` TAO in their free balance, to withdraw or use.
* The long pays interest on `L`. The interest is due in TAO. The chain sells a part of `A` into the pool for it, with no swap fee, and burns the TAO the sale pays. Interest is never taken from the holder's free balance.
* The long ends in one of three ways:
  * **close**: the holder repays `L`; accrued interest is paid from `A`; the pool gets back exactly what was lifted; the rest of `A` is returned;
  * **default**: an interest charge leaves no collateral;
  * **deregistration**: the subnet is dissolved.
* **A long never ends by time** (decision 42). There is no maximum duration and no expiry.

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

`SubnetMovingPrice`, mainnet's existing moving price, is the deregistration settlement price of the shorts (v2.3 section 10). Longs do not read it.

Deregistration ranking is unchanged: `get_network_to_prune` stays exactly as on mainnet `main`. The diff to pallet-subtensor's prune logic must be zero. Emission keeps its own prices. A lift removes TAO and alpha in proportion, so it does not move the price the ranking uses.

## 3. Who can open, and how much

`open_long(netuid, lifted_tao, collateral_alpha, hotkey)` checks, in this order:

1. `IsLongingEnabled` is true, and the chain recorded the subnet's pool at the start of this block (`SPEC-v2.3.md` section 2). Otherwise `LongingDisabled`. No long opens in the block in which the first switch of the pallet is turned on (FILL-IN 10).
2. The subnet is not being dissolved. Otherwise `DissolutionInProgress`.
3. The subnet is in the emission set, meaning the coinbase emits to it now (`get_subnets_to_emit_to`). Otherwise `SubnetNotInEmission`.
4. The caller has no open long on this subnet. One long per coldkey per subnet; otherwise `PositionExists`. The caller is also within the per-holder position limit: 32 positions, shorts and longs together; otherwise `TooManyPositions`. A short on the same subnet does not block a long.
5. `L > 0` and the lift leaves `T_after > 0` and `R_after > 0`. Otherwise `InvalidAmount`.
6. **Minimum size:** `L ≥ min_notional`, default **10 TAO** (the same parameter as shorts). Otherwise `BelowMinNotional`.
7. **Lift cap** (section 5). Otherwise `LongInterestCapExceeded`.
8. **Cover** (section 4). Otherwise `CoverageNotMet`.
9. The caller has at least `A` staked on `hotkey` on this subnet, free to leave: stake that a conviction lock or a miner collateral holds does not count. Otherwise `InsufficientStake`.

Then the chain takes `A` out of the named hotkey's stake onto the position's books, lifts `L` TAO and `α_lift = ⌊L × R / T⌋` from the pool (price unchanged except for at most a 1-rao rounding effect), pays `L` to the holder's free balance, records the position and schedules its first interest charge (section 7). Event: `LongOpened { who, netuid, lifted_tao, lifted_alpha, collateral }`.

There is no minimum pool size, no deposit, no increase and no age gate. The open pays no TAO in: a long has no interest balance. When longing is switched off, only new opens stop. Close, interest, default and deregistration settlement all keep working.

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
  * The most interest is every block of the headroom's horizon, `max_long_duration_blocks`, at the rate cap: `I_max = ⌈L × rate_cap_bps × max_long_duration_blocks / (10,000 × 2,628,000)⌉`. The horizon ends nothing: a long never ends by time (section 9; FILL-IN 43).
  * The pool after a dump holds all the alpha but this long's: `R_d = max(X − (A + α_lift), R_after)`. Its TAO is what the pool's invariant leaves it: `T_d = ⌊T_after × (R_after / R_d)^(w_α / w_τ)⌋`. `T_after` and `R_after` are the reserves after this open's lift.
  * `h = net + 1`. `net = R_d × ((T_d / (T_d − I_max))^(w_τ / w_α) − 1)` is the alpha the pool's invariant asks for `I_max` TAO, rounded up. An interest sale pays no swap fee (decision 28), so `h` has no fee in it.
  * If `I_max ≥ T_d`, the dumped pool cannot pay that interest at any size of sale. No amount of alpha covers the lift, and the open is refused.

**Why this amount.** A trade leaves the pool's invariant `T^w_τ × R^w_α` as it is. The lift takes the share `l` of both reserves, so it lowers the invariant by the factor `1 − l`. If the holder never repays, the pool must get alpha in place of the TAO. Alpha is worth least to the pool when the pool is full of it: when all the alpha the subnet has has been sold into it. That pool holds `X` less this long's alpha. Adding `c` alpha to it raises the invariant by the factor `(X / (X − c))^w_α`. That gives back the factor `1 − l` when `c = X × (1 − (1 − l)^(1 / w_α))`. A pool that holds less alpha needs less. So a long that holds this much alpha at its default makes the pool whole, whatever part of the alpha of the open was sold into the pool and whenever.

Interest is paid by sales of collateral. After a dump the alpha is cheap, so the interest sells more of it. `h` is the alpha the most interest can sell on the dumped pool. After all the interest, the dump cover is still there.

**Rounding and scope.**

* Every part is rounded up, in the pool's favour.
* The cover is checked only at open. `A` is fixed at open and is not rechecked. Later changes (alpha the chain emits, alpha that shorts mint, a longer horizon of the headroom) do not close or recheck open longs.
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

The sum uses stored `L`, not current value, so it does not creep as the price moves. It changes by exactly the change in a position's stored `L`:

* `+L` on open;
* `−L` on close, default and deregistration settlement.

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

* **There is no top-up and no withdrawal**, for longs and for shorts (design change of 2026-12-02 14:14 UTC). A position is opened, and then it is closed in full, defaults or is settled at deregistration. `A` is fixed at open. After that `A` only falls, by the alpha sold for interest.
* **Close** `close_long(netuid)` closes the **whole** position. There is no partial close. Steps:
  1. Settle accrued interest from `A` (section 7): the chain sells the alpha that pays it and burns the TAO. The interest sale always counts as done (decision 25). A close is never refused for its interest, and no interest is taken from the holder's free balance.
  2. Take exactly `L` TAO from the holder's free balance. The holder's account stays alive. Refuse with `InsufficientBalance` if they cannot pay it. A refused close changes nothing.
  3. Put **exactly** `L` TAO and **exactly** `α_lift` back into the pool. The price may move. The move is bounded by the lift cap (at the 1% launch cap, even a price that halves during the loan moves the close price by about half a percent). No alpha is burned or created.
  4. Return what is left of `A` to a stake of the holder that the holder can use (decision 38): the original hotkey, or the owner hotkey of the subnet if the original hotkey cannot take it. If neither can take it, the close is refused with `HotKeyAccountNotExists` and changes nothing (FILL-IN 23). Remove the position and its interest schedule, and lower `LongLiftTotal` by `L`.
  Event: `LongClosed { who, netuid, lifted_tao, lifted_alpha, interest_burned, collateral_returned }`.
* A close is refused with `DissolutionInProgress` while the subnet is being dissolved (section 10).

## 7. Interest

The rate formula is the same as shorts in `SPEC-v2.3.md` section 7. Only utilisation and the payment source differ.

**Base rate.**

`base = min(max(apr, y + m), cap)`

with `apr` = **20%**, `m` = `yield_margin_bps` = **5 percentage points**, `cap` = **200%**.

`y` is a simple approximation of the subnet's staker yield, chosen on 2026-12-03 (decision 34), the same as for shorts (v2.3 section 7):

`y = 2 × r`, in bps: `y_bps = 2 × r × 10,000`

* `r` is the subnet's root proportion, the chain's own `root_proportion(netuid)`: `w × T_root / (w × T_root + alpha issuance of the subnet)`, with `w` the TAO weight and `T_root` the TAO on the root subnet. It is a fraction from 0 to 1.
* `y` reads nothing else: no emission, no emission-set check, no `SubnetAlphaOut` and no validator share.
* `y_bps` is rounded to the nearest bps. It is at most 20,000.
* Examples: `r = 12.83%` gives `y = 25.66%` and `base = 30.66%`. `r = 96%` gives `y = 192%` and `base = 197%`.

The parameters `apr_bps`, `yield_margin_bps`, `rate_cap_bps` and `charge_interval_blocks` are the same store as shorts.

**Rate.** With utilisation `u = L / sale(A)`, on the `A` the position holds now:

`rate = min(cap, base × max(1, u))`

`sale(A)` is measured on the live pool with the lift still out. If `sale(A) = 0`, `u` is treated as above the cap and `rate = cap`: that check-up charges the top rate. The rate is linear above `u = 1` and has no exponent parameter. The rate is not scaled by how full the lift cap is.

At open the dump cover puts `u` at about `1 / (2X/R − 1)` on a constant-product pool: about 1/7 on a pool that holds a quarter of the subnet's alpha, and never much above 1. The rate stays at `base` until `sale(A)` falls to `L`. After that it rises toward the cap as the loan gets close to underwater.

**Accrual.**

* Interest accrues per block on `L`. It is due in TAO: `L × rate / (10,000 × 2,628,000)` for each block.
* The base rate and the cap of every block count in full. Each subnet with open positions keeps running sums of them in its debt index (the index of v2.3 section 7), stepped once per block per subnet. No long is visited per block.
* The utilisation `u` is read once when a position accrues: at a scheduled charge and at a close. It applies to the blocks since the position's previous accrual. `sale(A)` is a swap simulation of one position's collateral; the chain runs it once per accrual, not once per long per block.
* With `u ≤ 1`, the usual case, the amount is the sum of the per-block amounts at the base rate, to the rao.

**Charge.**

* Interest is **charged** once in every window of `charge_interval_blocks`, default **1,800 (4 times a day)**, at a random block of the window (decision 40).
* The windows are the chain's blocks cut into runs of `charge_interval_blocks`, the same for every position, short or long: window `n` is the blocks `n × interval` to `(n + 1) × interval − 1`. A long is charged once in each window after the one it was opened in, and after a charge its next charge is in the next window. There is no grid of each position any more.
* **The block of a charge is random and is decided at that block**, by the rule of `SPEC-v2.3.md` section 7, "The schedule": at each block of the window, a long that has not been charged in the window is charged with probability one over the blocks the window has left. The coin reads the hash of the parent block, mixed with the id of the position and the window. No one knows the block ahead of time.
* The amount is everything owed since the charge before. Two charges of a long are between 1 and `2 × interval − 1` blocks apart.
* The charges of a block run in `on_initialize`. There is no per-block budget (decision 41): every long the draw picks in a block is charged in that block.
* A charge that runs late is one charge, for all the blocks since the charge before.
* A close also settles the accrued interest first, the same way. A deregistration settlement charges no interest (section 10).

**What a check-up does** (decisions 29 and 40). A charge is the check-up of a long. It runs once in every charge window, at a random block. It charges the interest of the blocks since the long's last accrual. If the charge leaves the long no collateral, the long defaults (section 8). Nothing else ends a long at a charge: a long never ends by time (section 9).

**Payment: a sale of collateral.** The interest of a long is paid from `A` (design change of 2026-12-02 14:14 UTC, corrected at 14:17 UTC). There is no TAO interest balance.

1. `due` is the interest accrued since the previous accrual, in TAO.
2. The chain takes from `A` the least alpha whose sale into the live pool pays at least `due`, or all of `A` if no part of it does. The alpha is rounded up.
3. The chain **sells** that alpha into the pool. The sale is a trade of the chain: it pays **no swap fee** (decision 28) and has no price bound. The alpha goes into the pool as in any sale, and the price moves as in any sale. The alpha is not burned.
4. The chain **burns** the TAO the sale paid. It leaves total issuance, and no pool and no account is credited.
5. **The interest sale always counts as done** (decision 25). The alpha of step 2 leaves `A` and goes into the pool, whatever the pool pays for it:
   * if all of `A` sells for less than `due`, all of `A` is sold, what the sale paid is burned, and the rest of `due` is not owed;
   * if the pool fills only a part of the sale, the rest of that alpha goes into the pool's reserve with no TAO out;
   * if the pool refuses the sale, all of that alpha goes into the pool's reserve with no TAO out, and nothing is burned.

   In each case the interest of those blocks is paid. A long carries **no unpaid interest**: there is no carried interest and no interest debt, at a charge or at a close. Nothing is ever taken from the holder's free balance for interest.

The TAO burned is the TAO the sale paid. When the collateral can pay, it is at least `due`, and above it only by the rounding of the alpha. Event: `LongInterestCharged { who, netuid, burned, alpha_sold, rate_bps }`.

**Sizing a sale.** "The least alpha whose sale pays an amount" is found against the swap's own simulation. The search starts at the pool invariant's own answer and corrects it with at most 6 simulations. If that does not reach the amount, a bisection of `A` with 10 simulations does; its result pays the amount and is above the least such alpha by at most `A / 2^10`. The same search sizes the collateral a default keeps (section 8). The weights count both limits.

**A charge that leaves no collateral is a default.** If a scheduled charge takes all of `A`, the long defaults (section 8). A dump alone does not cause this: the headroom of section 4 pays the most interest the long can owe on the pool after a dump of the alpha of the open.

**No swap fee, and no dust rule.** An interest sale pays no swap fee, so no fee alpha is sold for the block author. The dust-fee rule of decision 21 is removed with the fee (decision 28).

**Parameter changes apply at once** (decision 33). Every sudo change of a parameter applies in the block of the call, also a change that raises a rate, exactly as for shorts. There is no delay, no pending change and nothing to cancel. Changes in `y` or `u` are not parameter changes and apply at the next accrual.

## 8. Default

A long defaults in one case: a scheduled charge that leaves it no collateral (decision 42). There is **no forced close** mid-life, and cover is not rechecked after open. The steps below are the general default; at a charge `A` is zero, so nothing is kept and nothing is refunded. Then:

1. Accrued interest is settled from `A` (section 7): collateral is sold and the TAO is burned. The interest sale always counts as done, so the long owes no interest after it. `D = L`.
2. `sale(A)` of the collateral that is left is measured on the live pool with the lift still out, with no swap fee, rounded down.
3. If `sale(A) ≥ D`, the chain keeps the least `a* ≤ A` such that a simulated sale of `a*` would pay at least `D`. `a*` is rounded up, in favour of the pool. The rest `A − a*` is returned to the holder's stake on the original hotkey.
4. If `sale(A) < D`, the pool keeps all of `A` and the stakers take the gap `D − sale(A)`. The holder is refunded no alpha. This is also what happens when the pool cannot make the trade at all (`sale(A) = 0`): **all of the long's alpha goes into the subnet's pool, and nothing goes to the holder** (decision 26).
5. `α_lift` and the kept alpha (`a*` or all of `A`) are deposited into the pool. `L` is not returned. The kept alpha goes into the pool in place of the missing TAO. The price will fall; that is the default.
6. The position and its schedule are removed, and `LongLiftTotal` falls by `L`.

A default at a charge that took all of `A` has no collateral left: nothing is kept and nothing is refunded, and the stakers take the gap `L`.

**Where the refund goes** (decision 38). The refund of a default, and the collateral a close returns, go to a stake of the holder that the holder can use: one it can unstake or move.

* The first choice is the original hotkey. If a hotkey swap retired it, the chain makes it the holder's hotkey again when its hotkey rules allow (decision 24).
* If the original hotkey cannot take the stake, the stake goes to the **owner hotkey of the subnet**, for the same coldkey. The event `CollateralReturnedToOwnerHotkey { who, netuid, hotkey, owner_hotkey, alpha }` reports it. The original hotkey cannot take the stake when its address is reserved as the destination of a coldkey swap, when the holder is at its limit of staking hotkeys, or when the hotkey owner policy refuses it. The stake does not follow a hotkey swap of the validator.
* The alpha never lands on an address that is no hotkey account. Stake there cannot be unstaked or moved.
* The owner hotkey is read as it is stored. A subnet that stores none gives no placeholder account, and an owner hotkey that is no hotkey account is not used.
* If the owner hotkey cannot take the stake either, a close is refused (FILL-IN 23). A default refunds nothing, so it cannot fail.

**The hotkey stays on the holder's list** (decision 39). While a long is open, its hotkey stays on the holder's list of staking hotkeys (`StakingHotkeys`), also when the long took all the stake on it. It counts toward the limit of that list like any other entry. A coldkey swap sees it among the hotkeys it moves, so a swap into an account that has opted out of new staking hotkeys is refused. The hotkey leaves the list when the long has ended, no stake of the holder is left on it, and no other open long of the holder uses it (FILL-IN 25).

Event: `LongDefaulted { who, netuid, lifted_tao, lifted_alpha, alpha_kept, alpha_refunded, tao_burned }`. Defaults can be front-run. That is accepted: MEV shield covers it and defaults are rare.

The dump cover of section 4 is sized for a default that keeps the collateral of the open at the horizon `max_long_duration_blocks`: then the alpha the pool keeps and gets back makes the pool whole, even after all the alpha the subnet had at the open has been sold into it. Section 13 has the reasoning and its limits. With no end by time, a long that is never repaid stays open and pays its interest by sales of `A` until a charge leaves it no collateral. What the cover guarantees in that case awaits the owner (FILL-IN 43).

## 9. No maximum duration

A long, of either kind, never ends by time (decision 42). There is no maximum duration, no end window, no expiry and no default by the chain at an end.

* A long ends only when its holder closes it (section 6), when a scheduled charge leaves it no collateral (section 8), or at the deregistration settlement of its subnet (section 10).
* The chain's only scheduled work on a long is its interest charge, once in every charge window (section 7).
* `max_long_duration_blocks` stays as a parameter, and is read only as the horizon of the interest headroom `h` of the dump cover (section 4). It ends no long, and a change of it touches no open long (FILL-IN 43).
* There is no `LongExpired`, `BuyLongExpired` or `CollateralReturnRefused` event.

## 10. Deregistration settlement

When a subnet is dissolved, every open position on it is settled by the dissolution **in pages, one page a block** (decision 43, which replaces the one call of decision 20). The settlement settles every short and every long and, after its last page, drops the subnet's lending records. A page does at most `MaxDissolveSettlementsPerBlock` steps; how the pages run is `SPEC-v2.3.md` section 10. Every position settles at what was frozen when the settlement started, so the number of pages and the order of the longs change nothing that a holder or the pot gets. Nothing in a page can fail.

The settlement walks no staker and pays no staker. **What the positions owe goes into the subnet's pot.** The cleanup's own staker walk is mainnet's and is not changed, except that it waits for the last page. It then pays the pot as it does today: every staker by its alpha, and the alpha that is no stake (the protocol's alpha, and on a newer subnet the pool's own) its usual share.

The cleanup starts the settlement once, when it has counted the subnet's alpha and before it pays any of the pot. The count is mainnet's own, and the start freezes it: `N_counted`, the alpha value of the stakers and of the alpha that is no stake.

**The collateral of a long is ordinary alpha in the split of the pot** (decision 17). It is not paid first, and it is not paid at the moving price.

**The share of a long is computed on the pot with the lifted TAO in it** (decision 23 of 2026-12-03 UTC). The longs took their lifted TAO out of the pool at the open, so the pot is lower by it. A share of the pot alone, with the lifted TAO then deducted as debt, charged a long twice for its lift. The share is now computed as if the lifted TAO of all the subnet's longs were back in the pot, and each long's own debt is deducted from its share.

Order of the settlement:

1. **No interest is charged**, on either side (decision 31; FILL-IN, awaiting Jacob: confirm for the paged settlement). The interest that accrued since a position's last charge is simply not paid.
2. The shorts are settled at `S_dereg`, the subnet's moving price, frozen at the start (v2.3 section 10). What they pay goes into the pot (`SubnetTAO`), page by page.
3. When no short is left, the settlement freezes three numbers, once, before it settles any long:
   * the pot `P` (`SubnetTAO`), with what the shorts paid in it;
   * the lifted TAO of the subnet's longs, `ΣL` (`LongLiftTotal`). It is not in the pot: the holders have it;
   * the alpha the pot is split over, `N = N_counted + Σ A`. `Σ A` is `LongCollateralTotal`. The collateral of the longs is in the denominator, as if it were still stake.
4. The longs are settled on that split, in two passes. The first sums what every long is owed, from a cursor, page by page; nothing moves and no long is removed. A coldkey swap in this pass corrects the sum, so each long is counted once. The second fixes what the pot can pay and the one factor below, and pays and removes the longs, page by page. A long is removed only when it is paid.
5. The pot is lowered by what left it, page by page: the holders' payments.

For each long:

* **Share.** `share = ⌊(P + ΣL) × A / N⌋`: the TAO the same alpha would get as stake if the lifted TAO of the longs were in the pot. It is rounded down, in the stakers' favour.
* **Debt.** `min(L, share)` is deducted from the share. The debt of a long is its lifted TAO, `D = L`: what a close would return. No interest is added to it. No TAO moves for the debt. The holder has had the lifted TAO since the open, and the part of the pot that the deduction leaves stays with the stakers.
* **Holder.** The settlement pays the holder `max(0, share − L)` out of the pot, in TAO. If `share < L`, the holder gets nothing, keeps the lifted TAO, and the stakers take the gap. Nothing is asked of the holder beyond the collateral.
* `LongLiftTotal` falls by `L`, `LongCollateralTotal` falls by `A`, and the position is removed.

Example. The pool held 1,000 TAO. One long lifted 100 TAO, so the pot holds 900 TAO. The collateral of the long is 20% of `N`.

* The share is 20% of `900 + 100`: 200 TAO.
* The debt, 100 TAO, is deducted. The holder is paid 100 TAO out of the pot.
* The holder ends with 200 TAO: the 100 TAO it lifted and the 100 TAO it is paid. That is what 20% of the alpha gets of 1,000 TAO.
* The stakers get the 800 TAO that is left in the pot: what 80% of the alpha gets of 1,000 TAO.
* On the pot alone the share was 20% of 900, 180 TAO, and the holder was paid 80 TAO. The lift was charged twice: once as the debt, and once as TAO missing from the pot.

The pot and the stakers:

* After the last page, the cleanup splits what is left of the pot over `N_counted`, as it does today. When the share of every long covers its debt, what is left is `(P + ΣL) − Σ share`, and per alpha this is at least `(P + ΣL) / N`: a staker gets at least the TAO per alpha that the collateral of a long got before its debt, as if no TAO had been lifted.
* When the share of a long is below its debt, the holder keeps lifted TAO that its share does not cover. That TAO is not in the pot, so the stakers get less per alpha than `(P + ΣL) / N`. The cover at the open (section 4) is what keeps this case rare.
* A long with a large `A` and a small `L` gets no more than its share. It cannot take more than the same alpha would as stake of the pot with the lifts in it.
* The sum of everything paid out of the pot is never more than the pot. No new TAO is minted. The lifted TAO is counted in the shares and is not in the pot. So when the share of one long is below its debt, what the other longs are owed can add up to more than the pot holds. The settlement then pays every long the same fraction of what it is owed: the pot over what all the longs are owed, both fixed before the first payment. The shortfall is spread over every long in proportion, and neither the order in which the settlement reads the longs nor the page a long is paid on matters (decision 36; open point 27; FILL-IN 19). The payments of all pages together never pass what the pot can pay.
* What the positions put into the pot is split like the rest of the pot. The alpha that is no stake takes its share of it. Mainnet's cleanup recycles that share. For a legacy subnet, its rule for the refund of the owner's lock reads the pot (v2.3 section 10).
* The holder of a long is paid by the settlement, not by the staker walk. If the collateral were put back on the holder's stake, the walk would pay the whole share, and the debt could not be taken from a payment that comes blocks later.
* The settlement uses the same infallible balance operations as the rest of lending: saturating math, existence not required, no keep-alive or existential-deposit failure path, and the amount moved is the amount read. There is no retry queue and no forced-settlement call.
* `α_lift` is not in the denominator. It is retired with the subnet and pays nothing. It stays counted in `SubnetAlphaOut`, with `A`, until the cleanup removes the subnet's counters.
* A subnet with no position costs a few reads and writes, and has no page.

**Weight.** The weight of a page is measured: a line in the shorts it settled, the claims it summed and the longs it paid. A long is read twice, once for its claim and once for its payment; a claim is charged as a full long settlement until it has a benchmark of its own (FILL-IN). It does not grow with the stakers, because the settlement does not walk them. A page weighs at most `MaxDissolveSettlementsPerBlock` steps of the costliest kind and the fixed parts; at 64 steps that is about 60 ms, 1.5% of a block. The cleanup runs a page only when the block has room for that bound. No cap bounds the positions of a subnet, and none needs to: a subnet with `s` shorts and `l` longs takes `s + 2l` steps, about `(s + 2l) / 64` blocks. 3,150 positions on each side settle in about 148 blocks.

Events: `ShortSettledOnDissolution` for each short (v2.3 section 10). For each long, `LongSettledOnDissolution { who, netuid, price, paid, refund }`. `price` is the TAO one alpha got in the split, `(P + ΣL) / N`. `paid` is the debt that was deducted and `refund` is what the holder got out of the pot: `paid + refund = share`, or less if the pot could not pay every long: then `refund` is the long's part of the pot (decision 36).

From the dissolution flag of the subnet to the last page of the settlement, no position of the subnet opens or closes, on either side: `close_long` and `close_short` are refused with `DissolutionInProgress` (decision 31). The scheduled charges of the subnet do not run. FILL-IN, awaiting Jacob: confirm that every open, close and charge stays refused until the last page.

## 11. Issuance and accounting

* A long does not mint or burn alpha, and it does not mint TAO. Alpha issuance is unchanged by open, charge, close or default. The lift moves existing pool alpha out of the pool's reserve; an interest sale, a close and a default move alpha into it. At deregistration the subnet's alpha is retired as it is today, including `α_lift` and `A`.
* `L` paid to the holder at open is existing pool TAO, not new TAO. On a successful close, that amount returns to the pool from the holder's free balance.
* Interest is burned and leaves total issuance: the TAO a sale of collateral paid. The pool pays that TAO and gets the sold alpha, as in any sale. The sale pays no swap fee. A deregistration settlement charges no interest.
* **Swap fees** (decision 28). The trades the chain makes for a long pay no swap fee: every interest sale, also the one inside a holder's `close_long`. The lift of an open and the return of a close are not swaps, so they have no swap fee either. A long has no trade of its holder's that pays a swap fee.
* The alpha a long locks (`A` and `α_lift`) is held on the pallet's books, in the position's record. It is counted in the alpha outside the pool (`SubnetAlphaOut`), it is no account's stake, and it earns nothing. A long locks no TAO, so it has no custody account. `L` is not kept by the chain after open.
* **Coldkey swap** (decision 32; v2.3 section 11). A swap is refused at the request if the new coldkey has any open lending position, short or long. When the swap is carried out, a new coldkey with any open position stops the whole swap, which reverts: nothing moves. Otherwise all positions move from the old coldkey to the new one.
* Ranking and emission are unchanged from `main`.

## 12. Interaction with shorts

A long and a short may both be open on the same subnet, including by the same coldkey (one of each).

A matched long and short can thin a pool: the long lifts TAO and alpha, and the short sells minted alpha into the thinner pool. Both sides pay interest, so the pair is not free. That is accepted. The lift cap still applies to the longs. The shorts have no cap beyond their cover (`SPEC-v2.3.md`, update 37).

There are no work budgets (decision 41). Charges of longs and shorts that the draw picks in a block all run in that block. Neither side ends by time (section 9). The dissolution settlement is one page a block for both sides, of at most `MaxDissolveSettlementsPerBlock` steps (section 10; decision 43).

The short rate is not scaled by how full either cap is (v2.3 decision, 2026-12-02 UTC). The long rate is not scaled that way either.

## 13. Attack reasoning

The main use of a long is a team taking TAO out of its pool without lowering the price. That puts stakers at risk if the team can keep the TAO and leave the pool worse off.

**The exit attack.** A holder of much alpha opens a long and gets `L` TAO. It sells all its other alpha into the pool. It never repays. With no cover, the holder ends with more TAO than a plain sale of all its alpha pays, and the pool pays the difference.

**Why the dump cover stops it.** A trade leaves the pool's invariant `T^w_τ × R^w_α` as it is. The lift lowers it by the factor `1 − l`. At the default the pool keeps the long's alpha and gets `α_lift` back. Section 4 sizes `A + α_lift` so that this alpha gives the factor back, even when the pool already holds all the other alpha the subnet had at the open. With the invariant back, and the same alpha in the pool, the pool holds at least the TAO it holds after a plain sale of that alpha. The TAO the pool paid out is the holder's gain plus the interest that was burned. So the holder gains no more than a plain exit pays, and the pool does not lose.

* **The time of the dump does not matter.** The cover counts alpha for the worst pool: the one that holds all the alpha of the open. A dump right after the open, midway, just before the horizon of the headroom or after the default has the same bound.
* **Interest cannot use up the cover.** After a dump the alpha is cheap and the interest sells more of it. The headroom `h` is the alpha the most interest can sell on the dumped pool. What is left still gives the factor back.
* **A split gains nothing.** The cover grows faster than the lift. Ten longs of a tenth need more alpha than the one long.
* **A pump gains nothing.** A holder can buy alpha first. The pool then holds more TAO and the cap allows a larger lift. But a pump is a trade: the invariant is as before. The cover is sized on the lifted share of the pumped pool and on all the alpha, the alpha the pump bought with it. The bound holds for the holder's TAO at the end less the TAO it pumped with.
* **A trade of the same block does not count** (decision 37). An audit found that a pump in the block of the open stretches the lift cap and the cover: the holder buys alpha, opens on the larger pool and sells the alpha back. The cap and the cover are therefore read from the pool of the start of the block. The other order is a dump in the block of the open: the pool of the start of the block is then the larger one, and a lift sized on it comes out of a pool that holds less TAO. The cover is sized for a dump after the open, not before it. So the open must pass on the live pool as well (FILL-IN 13). A test runs both orders.
* **The cap can be raised.** The bound does not depend on the cap. The tests run the attack at lift caps of 1%, 5%, 10% and 20%, on a constant-product pool and on pools of alpha weight 0.4 and 0.6, with each time of the dump. In every case the holder ends with no more than the plain exit, and the pool's invariant is not below its start. With the check off, the same holder takes TAO from the pool.

**What the cover does not cover.** `X` is the alpha supply at the open and nothing more (decision 27). Alpha that comes later is not covered: the alpha the chain emits while the long is open, and the alpha that shorts mint. The headroom `h` reads `max_long_duration_blocks` and the rate cap of the open: a horizon or a rate cap that sudo raises later is not covered either. A long that is never repaid and lives past that horizon is FILL-IN 43. With `dump_cover_bps` below 10,000 the pool is made whole only in part. With zero there is no cover.

**Why interest cannot be skipped.** Interest is taken from `A` by the chain. The holder has no balance to leave empty, so a long cannot run without paying.

**Why an alpha count, not a value.** The first cover valued the collateral at its sale value and asked for four times the lift. A value is a price. A price can be pushed up before the open, and it does not hold after a dump, so the cap had to stay small. A count of alpha has neither weakness: a dump moves the price and does not change the count.

**Why no forced close.** Interest rises as `sale(A)` falls toward `L`, which pushes the holder to repay. There is no mid-life liquidation: the same choice as shorts. A long ends by its holder's close, a default at a charge, or the deregistration settlement (section 9).

## 14. Parameters

All parameters are sudo-settable, and every change applies in the block of the call (decision 33). Interest-rate parameters, and `min_notional` are the v2.3 stores, shared with shorts. The enable flag, the dump cover, the cap and the horizon of the cover's headroom are long-specific. All numbers are launch hyperparameters.

| Parameter | Default | Bounds | Setter |
|---|---|---|---|
| `IsLongingEnabled` | false at launch | bool | `set_is_longing_enabled` |
| `IsBuyLongingEnabled` (section 20) | false at launch | bool | `set_is_buy_longing_enabled` |
| `dump_cover_bps` | 10,000 (the whole dump cover) | 0 – 100,000; 0 turns the cover check off | `set_long_params` |
| `max_long_share_bps` | 100 (1% of the pool TAO, at the start of the block and live) | 1 – 10,000 | `set_long_params` |
| `max_long_duration_blocks` (the horizon of the cover's interest headroom; it ends nothing) | 50,400 (7 days) | 7,200 – 2,628,000 | `set_long_params` |
| `min_notional` | 10 TAO (shared with shorts) | 0.1 – 10,000 TAO | `set_lending_params` |
| `apr_bps` | 2,000 (20%), shared | 1 – 10,000 | `set_lending_params` |
| `yield_margin_bps` (m) | 500 (5 pts), shared | 0 – 10,000 | `set_lending_params` |
| `rate_cap_bps` | 20,000 (200%), shared | `apr_bps` – 10,000,000 (100,000% a year; FILL-IN 20) | `set_lending_params` |
| `charge_interval_blocks` | 1,800, shared | 1 – 7,200 | `set_lending_params` |

There are no per-block work budgets (decision 41): `max_charges_per_block`, `max_expiries_per_block`, their hard maxima and `set_work_budgets` are removed.

Changing a default never rewrites a live chain's stored parameters. A fresh initialisation (the longs upgrade) writes these defaults. `IsLongingEnabled` starts false. Sudo switches it on. The start-up step runs at every runtime upgrade and writes only what is missing (`SPEC-v2.3.md`, update 30; FILL-IN 9).

`dump_cover_bps` is the first field of the stored long parameters. The cover multiple of the first design was in that place. A chain that stored the long parameters under that design (a test chain) reads its old value, 40,000, as `dump_cover_bps` until sudo sets it. No live chain has the pallet. A genesis and the first upgrade write 10,000.

## 15. Extrinsics, events, errors, storage

**Calls** (pallet-lending, in addition to v2.3):

* user calls: `open_long`, `close_long`;
* root calls: `set_is_longing_enabled`, `set_long_params`.

`set_lending_params` already exists for shorts and also applies here. Call index 13, which was `set_work_budgets`, is unused (FILL-IN 38). There is no top-up call for either side.

Runtime API views: `long_params`, `market(netuid)` also reports `LongLiftTotal`, long cap room and the long base rate, `long_position`, `longs_of`, `quote_open_long` (the lifted alpha and the alpha the cover asks for), `quote_close_long`.

**Events:**

* switch and parameters: `IsLongingEnabledSet`, `LongParamsSet`;
* positions: `LongOpened`, `LongClosed`, `LongInterestCharged`, `LongDefaulted`, `LongSettledOnDissolution`, `PositionRekeyed` (coldkey swap, shared);
* the return of collateral, for both kinds of long (section 8): `CollateralReturnedToOwnerHotkey`.

**Errors:**

* `LongingDisabled`, `DissolutionInProgress`, `SubnetNotInEmission`;
* `PositionExists`, `TooManyPositions`, `NoPosition`;
* `InvalidAmount`, `BelowMinNotional`, `LongInterestCapExceeded`, `CoverageNotMet`;
* `InsufficientStake`, `InsufficientBalance`, `InvalidParams`, `Overflow`. A long has no `CloseInsolvent`: that error is of the shorts only;
* a close whose collateral no hotkey can take fails with `HotKeyAccountNotExists`, an error of pallet-subtensor (section 8).

**Storage** (pallet-lending, in addition to v2.3):

* `IsLongingEnabled`;
* `LongParamsStore`;
* `LongPositions` (holder, netuid) → \{`L`, `α_lift`, `A`, `hotkey`, `opened_at`, accrual, `charge_by`\}. `charge_by` is the last block of the window of the next charge;
* `LongLiftTotal[netuid]`;
* `LongCollateralTotal[netuid]`, the running sum of `A` over the subnet's open longs. It rises by `A` at an open. It falls by the alpha an interest sale sold, and by the collateral a long still held when it ended (close, default, deregistration settlement). The entry is removed when it is zero. The deregistration settlement reads it for the split of the pot;
* longs share `HolderPositions`, `TotalPositions`, the debt index `DebtIndexes` (which also carries the rate sums of the longs), and the schedule of charges, `Schedule` (`SPEC-v2.3.md` section 13). `DissolveProgress` records a dissolution settlement in progress, for both sides (`SPEC-v2.3.md` section 13).

pallet-subtensor: `LendingInterface::uses_staking_hotkey(coldkey, hotkey)` tells the staking code whether an open long of the coldkey uses the hotkey; the code that drops an unused staking hotkey from a holder's list asks it (decision 39). The lending hooks of the dissolution cleanup: `on_dissolve`, called once, when the cleanup has counted the subnet's alpha and before its staker walk, gets that count and starts the settlement; then `settle_dissolution_page` runs one page a block while `dissolution_pending` holds, when the block has room for `dissolution_page_weight` (section 10; decision 43). The staker walk is not changed, except that it waits for the last page.

## 16. Invariants

Each of these is checked in try-state and in tests.

1. Σ `L` over a subnet's open longs = `LongLiftTotal[netuid]`.
2. Each long's record holds exactly that position's `A` and `α_lift`. The alpha the longs of a subnet hold is outside the pool: Σ `A` + Σ `α_lift` ≤ `SubnetAlphaOut`. A long locks no TAO.
3. Every open ends with `A + α_lift` at or above the dump cover of the lift and its interest headroom (section 4), on the pool of the start of the block and on the live pool, unless `dump_cover_bps` is zero. One long of `A` split over any number of longs gets no more total lift than the one long. The check reads no price. A long that is never repaid and is settled as a default at the horizon `max_long_duration_blocks`, with all the other alpha the subnet had at the open sold into the pool at any time, leaves the pool's invariant no lower than before the open, and its holder with no more TAO than a plain sale of the alpha pays (FILL-IN 43).
4. Every open ends with `LongLiftTotal ≤ max_long_share_bps × T / 10,000`, with `T` the pool TAO after the lift, on the pool of the start of the block and on the live pool.
5. A long never mints or burns alpha, and never mints TAO. Alpha issuance does not change at open, charge, close or default.
6. Interest charged = TAO burned = the TAO the sale of collateral paid. The pool's TAO falls by it and the pool's alpha rises by the alpha sold: all of it, with no swap fee. No charged interest reaches any account, and none is taken from the holder's free balance.
7. No long carries unpaid interest, at any time. After a charge, no open long has a collateral of zero; such a position has defaulted. `A` only falls, and only by the alpha sold for interest.
8. `apr ≤ base ≤ rate ≤ cap` at every accrual.
9. No long is ended by time. A long ends only by its holder's close, a default at a scheduled charge, or the deregistration settlement of its subnet. Every open long of a live subnet has exactly one scheduled charge, in the window of its next charge.
10. A dissolution settles each of its longs exactly once, on one of the pages of the subnet's settlement, on the share `⌊(P + ΣL) × A / N⌋` that the same alpha would get as stake of the pot with the lifted TAO of the longs in it, with `paid + refund = share` (the refund is lower only when the pot cannot pay every long: then every long is paid the same fraction of what it is owed), with no interest charged, and never fails. The debt `paid` is deducted and not moved. Every claim is on the one split frozen when the last short is settled, and the payments of all pages never pass what the pot can pay. After the last page the subnet has no position, no lending book and no record of the settlement. When the share of every long covers its debt, a staker gets at least the TAO per alpha that the collateral of a long got before its debt. The sum of everything paid out of the pot is at most the pot.
11. Parameters are within bounds. A change applies in the block of its call; there is no pending change.
12. Deregistration ranking is identical to mainnet's. Opening a long does not move the spot price or the moving price. An interest charge is a small sale of collateral, which moves the spot price as any sale does. Lending never writes the moving price that the ranking reads.
13. A successful close returns exactly the stored `L` and exactly the stored `α_lift` to the pool, and returns to the holder all of `A` that interest did not sell.
14. Σ `A` over a subnet's open longs = `LongCollateralTotal[netuid]`, through every open, interest sale, close, default and deregistration settlement.

## 17. Not in this spec

Not included: forced close or liquidation, partial close, increase, top-up of either side, withdrawal of `A` mid-life, a TAO interest balance, interest credited to the pool or to any account, interest burned as alpha, valuing collateral at spot, a sale-value cover multiple for longs, valuing collateral at the lower of the spot price and the moving price, valuing collateral behind the collateral already locked, paying collateral at the moving price at deregistration, a batched or resumable deregistration settlement, interest at the deregistration settlement, unpaid or carried interest of a long, interest taken from the holder's free balance, a swap fee on the trades the chain makes for lending, emission or short-mint terms in the dump cover, a rate tightening delay, a recheck of open longs when another long opens, putting the lift back at today's price (no burning or creating alpha on close), scaling the long or short rate with cap fill, minting TAO, a new price average, mint floors, mint gates, a deposit, a minimum pool size, an EMA or other extra threshold, a maximum duration or any end by time (decision 42), and any other change to v2.3 shorts.

## 18. Decisions (Jacob, 2026-12-02 to 2026-12-05 UTC)

1. **Purpose.** A long is a team raising TAO from its own pool without lowering the price. Anyone may open.
2. **Mechanism.** Lift `L` TAO and matching alpha out of the pool; the holder receives `L`; price is unchanged and the pool is thinner.
3. **Collateral.** Alpha, valued at sale value, at least 4× `L` at open (`cover_bps` 40,000). Replaced by decision 19: the cover counts alpha.
4. **Interest.** Same rate formula as shorts; due in TAO; paid by a sale of collateral through the normal swap; the TAO is burned; a charge the collateral cannot pay is a default; rate raises wait 3 days. Changed on 2026-12-03: the sale pays no swap fee (decision 28), it always counts as done (decision 25), and rate raises apply at once (decision 33).
5. **Default.** Mirror the short: the pool keeps just enough of `A`, at sale value, to cover `D`; the rest is refunded; no forced close.
6. **Cap.** 1% of live pool TAO, raised later by sudo. One long can fill it.
7. **Duration.** 7 days, the same launch setting as shorts, sudo-settable on its own.
8. **Deregistration.** Stakers repaid first, remainder to the holder, in a batched walk like the one of the shorts. Replaced on 2026-12-02 by decision 17 (the collateral gets a pro-rata share of the pot, not the frozen `SubnetMovingPrice`) and by decision 20 (one call, no batches; replaced by decision 43: pages).
9. **Close.** Return exactly what was lifted. The price may move. No burning or creating alpha.
10. **Enable.** Sudo switch, starting false, in the same style as `IsShortingEnabled`.
11. **Eligibility.** Emission-set subnets only, one long per coldkey per subnet, minimum `L` of 10 TAO.
12. **Shipping (2026-12-02 12:58 UTC).** Longs ship in the same runtime upgrade as shorts. Each side has its own sudo switch; both start off at genesis and after the upgrade. This replaces "shorts ship first, longs are a later upgrade".
13. **Cover at open (2026-12-02 14:12 UTC).** `sale(A) ≥ M × L` values `A` on the pool after the lift, not before it. Replaced by decision 19. The rates are unchanged: the base rate of a long is `min(max(apr, y + m), cap)`, with no other term.
14. **No top-ups (2026-12-02 14:14 UTC).** Neither side has a top-up: no `add_collateral`, no `add_long_collateral`, no `add_long_interest`. A position is opened, then closed in full, expired, defaulted or settled at deregistration. Collateral is fixed at open.
15. **Interest from the collateral (2026-12-02 14:14 UTC, corrected 14:17 UTC).** There is no TAO interest balance `I`. Each charge takes from `A` the least alpha whose real sale pays the interest due, sells it through the normal swap and burns the TAO received. The alpha is not burned. If `A` cannot pay, all of `A` is sold, the TAO is burned and the long defaults. A close, an expiry and a default settle accrued interest the same way first. Changed on 2026-12-03: there is no unpaid interest (decision 25), and a deregistration charges no interest (decision 31).

16. **Split-proof cover (2026-12-02).** An open valued its collateral as the sale after all the alpha already locked in the subnet's open longs. The valuation is replaced by decision 19: the cover no longer reads a sale value, and the dump cover is split-proof by itself. The running total of locked collateral per subnet (`LongCollateralTotal`), with its try-state check, stays: decision 17 reads it.
17. **Deregistration payout (2026-12-02).** The collateral of a long is not paid first at the frozen moving price. It is ordinary alpha in the split of the pot: it gets the pro-rata share every staker gets, in the same denominator. The long's debt is deducted from that share and goes to the stakers (since decision 22 it stays in the pot, which the cleanup's walk pays). The holder gets `max(0, share − D)`. Rounding is in the stakers' favour. Decision 23 changes what the share is computed on.
18. **Lower of spot and moving price at open (2026-12-02).** At open only, the collateral was valued at `min(spot, SubnetMovingPrice)` per alpha. Replaced by decision 19: nothing at an open reads a price.
19. **Dump cover (2026-12-02).** The 4× sale-value cover of a long and its parameter are removed. At open, `A + α_lift ≥ ⌈X × (1 − (1 − l)^(1 / w_α)) × dump_cover_bps / 10,000⌉ + h`, otherwise `CoverageNotMet` (section 4). `dump_cover_bps` is a new sudo parameter, default 10,000; zero turns the check off. The cover of the shorts is not changed. The purpose is that a long that is never repaid cannot take TAO from the pool, whatever is dumped and whenever, so the lift cap can be raised.
20. **One settlement, in one block (2026-12-02).** Lending's part of a dissolution is atomic: every short and every long in one call, with no batch, no waiting share and no progress record. Its full weight is charged. Mainnet's own cleanup loop is not rewritten. The first form of this decision also paid every staker share in the call; decision 22 replaces that part. Replaced by decision 43: the settlement runs in pages.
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
31. **Dissolving subnet (2026-12-03).** Closes are refused on both sides, and the deregistration settlement charges no interest at all: the interest that accrued since the last charge is simply not paid. Shorts pay into the pot first. Then the collateral of the longs splits the pot like stake: a long gets its share minus its debt, in TAO, and the lifted alpha is not in the split. The interest charge is removed from the dissolution path (section 10).
32. **Coldkey swap (2026-12-03).** A swap is refused at the request if the new coldkey has any open lending position. When the swap is carried out, a new coldkey with any open position stops the whole swap, which reverts. Otherwise all positions move from the old coldkey to the new one (section 11; v2.3 section 11).
33. **Sudo parameter changes all apply at once (2026-12-03).** The rate tightening delay is removed: `PendingLendingParams`, `rate_delay_blocks` and the pending logic are gone. The upper bound of `rate_cap_bps` is 10,000,000 (100,000% a year); the default stays 20,000 (200%). The other bounds are unchanged (sections 7 and 14).
34. **Staker yield (2026-12-03).** `y = 2 × root_proportion`, a simple approximation of staker yield chosen on 2026-12-03, for shorts and for longs. It replaces the yield measured from the last block's emission. The base rate is unchanged: `min(max(apr, y + m), cap)` (section 7). `y_bps` is rounded to the nearest bps: this part Jacob did not state.

35. **Choices kept as coded (2026-12-04).** Decisions 23 to 34 and section 19 list choices that Jacob had not stated. Jacob reviewed them and decided on 2026-12-04 UTC to keep each of the choices below as it is coded. No code changed with this decision.
    * **Collateral that would sell for zero** (decision 25; sections 6, 7 and 8). If the collateral of a long would sell for zero at a check-up or at a close, all of it goes into the pool.
    * **An expired long defaults** (decision 29; section 9; open point 9). The expiry queue defaults an expired long. The chain never takes `L` from the holder's free balance.
    * **The dump cover** (decision 27; section 4; open point 1). `X` counts only the current alpha issuance of the subnet. It has no term for future emission and no term for the alpha that shorts mint.
    * **The interest headroom** (decision 28; section 4; open point 4). `h` has no swap-fee term.
    * **The expiry queue** (decision 30; section 9). Of a short and a long opened in the same block, the short is taken first.
    * **The deregistration share** (decision 23; section 10; open points 10, 27 and 28). `LongLiftTotal` is read once, before any long is settled. Each long is paid at most what the pot still holds, in the order the call reads the longs (replaced by decision 36: a pot that cannot pay every long is split in proportion). A long whose share is below its debt gets nothing and keeps the lifted TAO.
    * **The deregistration settlement** (decision 20; section 10; open point 14). It has no hard weight limit. It stays one call, and its measured weight is charged in full. Replaced by decision 43: each page is bounded, one a block.
    * The decisions of the same day on shorts are in `SPEC-v2.3.md`, updates 27 and 28.

36. **A pot that cannot pay every long is split in proportion (2026-12-04).** When a subnet dissolves and the pot cannot pay every long what it is owed (its share less its debt), the shortfall is spread evenly over the longs, in proportion to what each is owed. It is no longer paid in the order the settlement reads the longs until the pot runs out (section 10). The rounding and the other parts that were not stated are FILL-IN 19.

37. **The lift cap and the dump cover read the pool of the start of the block (2026-12-05).** Decided by Jacob on audit finding L4. It is a rule for both kinds of long, the borrow (the walk-away long) and the buying long: the lift cap (the borrowing cap) and the dump cover of an open are computed on the pool that the chain recorded at the start of the block. A trade earlier in the same block does not move them. With no record for the block, the open is refused. Where the record comes from is FILL-IN 10. The second check, on the live pool, is not part of this decision: it is FILL-IN 13.

38. **The collateral of a long goes back to a stake the holder can use (2026-12-05).** Decided by Jacob on audit finding L1. When a long of either kind ends and its stored hotkey cannot take the alpha back as a usable stake position, the alpha goes to the owner hotkey of the subnet (`SubnetOwnerHotkey`), for the holder's coldkey. The cases the audit named: a hotkey swap retired the hotkey and its address was then reserved as the destination of a coldkey swap; the holder is at its limit of staking hotkeys; the hotkey owner policy refuses it. The long does not follow the hotkey swap of the validator. No failure is ignored. `SubnetOwnerHotkey` has a default value, a placeholder account: the entry is read as it is stored (`try_get`) and is used only if it is a hotkey account (its `Owner` row exists). If the owner hotkey cannot be used either, the chain refuses and does not strand the alpha; how it refuses is FILL-IN 23. On the dissolve path lending settles every long before the cleanup removes `SubnetOwnerHotkey` (the settlement starts when the cleanup has counted the subnet's alpha, and its pages run before the staker walk; the removal is in a later phase), and a dissolution pays a long in TAO, so it returns no alpha to a hotkey. Section 8 has the rule. Before, a failure to make the hotkey the holder's again was ignored, and the alpha landed on an address where `remove_stake`, `move_stake` and `unstake_all` refuse it.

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
42. **Positions never end by time (2026-12-07).** There is no maximum duration and no expiry, for borrows and buying longs alike (and for shorts: `SPEC-v2.3.md`, update 36). A long ends only by its holder's close, a default at a scheduled charge that leaves it no collateral, or the deregistration settlement of its subnet.
    * Removed: the end window and the end lanes of the schedule, the chain's default of a long at its end and its retries, the events `LongExpired`, `BuyLongExpired` and `CollateralReturnRefused`, the views' `ends_from` and `ends_by`, and the weights and benchmarks of the ends.
    * Kept: `max_long_duration_blocks`, read only as the horizon of the interest headroom of the dump cover (section 4; FILL-IN 43).
    * It supersedes section 9 as it stood, decision 7, decision 30, the end parts of decisions 29, 35 (an expired long defaults; the expiry queue), 40 and 41, open point 9, invariant 9 as it stood, and FILL-INs 5 (the end date), 23 (the expiry), 29, 33, 34 (the end) and 35 (`ends_from` and `ends_by`).

43. **The dissolution settlement runs in pages (2026-12-07).** Decided by the owner: no cap on the positions of a subnet; the settlement is paged across blocks, with a bounded number of steps a block. Every position settles at the price frozen when the settlement started, and nothing is lost or paid twice. `SPEC-v2.3.md`, update 39, has the rule for both sides.
    * For longs: two passes on one split, frozen when the last short is settled. The first sums the claims from a cursor and moves nothing; a coldkey swap in it corrects the sum. The second fixes what the pot can pay and the factor, and pays and removes the longs; a long is removed only when it is paid, so none is paid twice.
    * It supersedes decision 20 and its open point 14, the one-call parts of section 10 and of decision 22, and invariant 10 as it stood.
    * FILL-INs, awaiting Jacob: the batch size (64 steps in the runtime); that every open, close and charge stays refused until the last page; that no interest is charged at the settlement; the weight of a claim.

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
11. **The debt deducted at deregistration stays with the stakers (decisions 22 and 23).** No TAO moves for it: the holder has had the lifted TAO since the open. The share counts the lifted TAO as if it were in the pot, and the deduction takes the long's own lift out again. The cleanup's walk then splits what is left of the pot over the alpha it counted. The long's own collateral is not in that count. The alpha that is no stake gets its usual share.
12. **When the settlement runs (decision 22).** The share of a long needs the alpha the pot is split over. Mainnet's cleanup counts it in a walk of several blocks. So the cleanup calls lending when that count is done, before it pays any of the pot, and passes the count. Lending does no walk of the stakers. Since decision 43 that call only starts the settlement; the pages run before the staker walk, which waits for the last. Between the dissolution flag and the call, the positions stay open; nothing can be opened or closed, and the interest of those blocks is never charged (decision 31).
13. **The holder of a long is paid by the settlement, in TAO.** The decision allowed the other way: put the collateral back on the holder's stake and let the walk pay it. That way has no place to deduct the debt: the walk pays the whole share blocks later, and lending keeps no state until then. Paying the holder `max(0, share − D)` in the call gives the same share and deducts the debt exactly.
14. **The weight of the settlement is charged in full (decision 20).** `settlement_batch_size` and its hard maximum are removed. The weight is a line in the positions of the subnet, and the cleanup records all of it for the block that runs the call. Replaced by decision 43: each page is charged its measured weight, and the cleanup runs a page only when the block has room for the bound of a page.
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
25. **`α_lift` at deregistration** is not in the denominator of the split and gets no share. Putting it in would lower every staker's payout for alpha that nobody is paid for.
26. **`LongSettledOnDissolution.price`** is the TAO one alpha got in the split, `(P + ΣL) / N`.
27. **The payments are never more than the pot (decision 23 did not state this).** The shares count the lifted TAO, and that TAO is not in the pot. When the share of every long covers its debt, the payments add up to at most the longs' part of the pot. When the share of one long is far below its debt, the payments of the other longs can add up to more than the pot holds. The settlement first paid each long at most what the pot still held, in the order it read the longs: a later long got less, or nothing. Decision 36 replaces that: every payment is scaled down by the same factor, in a second pass over the longs. Nothing can fail, and the stakers get only what the rounding leaves.
28. **A long whose share is below its debt (decision 23).** The holder is paid nothing and keeps the lifted TAO. The stakers take the gap, and the other longs do not: their shares still count the whole `ΣL`.

## 20. Buying long

There are two kinds of long. The first is the walk-away long of sections 1 to 19: the holder gets the lifted TAO. `btcli` calls it a **borrow** (`btcli lending borrow`). The second is the **buying long** (`btcli lending long`): the holder gets no TAO.

The holder locks alpha. The pool lifts TAO the same way a borrow does, and the same call spends that TAO buying alpha from the same pool. The bought alpha is locked with the holder's alpha. The holder never receives the TAO. A buying long gains alpha when the price rises and loses alpha when it falls.

Each kind is gated by sudo, with a switch of its own. The switch of the buying long is `IsBuyLongingEnabled`, off at genesis and after the first upgrade. Shorts, borrows and buying longs are gated separately.

Chain calls: `open_buy_long(netuid, lifted_tao, collateral_alpha, hotkey, min_alpha_out)`, `close_buy_long(netuid)`, `set_is_buy_longing_enabled(enabled)`. The borrow calls stay `open_long` and `close_long`.

Everything that section 20 does not name is as for a borrow: the checks of an open and their order (section 3), the dump cover (section 4), the lift cap (section 5), the interest (section 7), the default (section 8), the absence of any end by time (section 9), the deregistration settlement (section 10) and the coldkey swap (section 11).

Events: `IsBuyLongingEnabledSet`, `BuyLongOpened`, `BuyLongClosed`, `BuyLongDefaulted`. The interest and the deregistration settlement use the events of a borrow, `LongInterestCharged` and `LongSettledOnDissolution`. Errors: `BuyLongingDisabled`, and `CloseInsolvent` for a close the locked alpha cannot pay. Storage: `IsBuyLongingEnabled`, `BuyLongPositions`. Runtime API: `buy_long_position`, `buy_longs_of`, `quote_open_buy_long`, `quote_close_buy_long`; `long_params` also reports the switch.

**Every fill-in of the pallet is listed here, in one numbered list.** Each one is a design point that the decisions did not state. Each awaits Jacob.

Fill-ins of the buying long:

1. **Cover (FILL-IN 1).** The dump cover is applied to the alpha the holder puts up. The bought alpha does not count toward that minimum. Why: the bought alpha comes out of the pool, so it cannot also be what makes the pool whole.
2. **Lift cap (FILL-IN 2).** Borrows and buying longs share `LongLiftTotal`, `max_long_share_bps` and the 10 TAO minimum. Why: both take the same TAO out of the same pool.
3. **Interest (FILL-IN 3).** Same rate, same charge interval, same check-ups as a borrow. Interest is paid by selling locked alpha, with no swap fee, and the TAO is burned. The event is `LongInterestCharged`.
4. **Close (FILL-IN 4, changed by FILL-IN 14).** The chain sells locked alpha, with no swap fee, to put the lifted TAO back into the pool, and returns the remaining alpha to the holder's stake on the same hotkey. No TAO is taken from the wallet. The short buy-back's safety margin is not applied to this sale. When the close is refused is FILL-IN 14.
5. **End date and default (FILL-IN 5).** The end date is superseded by decision 42: a buying long never ends by time. A default keeps the alpha whose sale would pay the lifted TAO and returns the rest to the stake. The lifted TAO is not taken from the holder, because the holder never received it.
6. **Price protection (FILL-IN 6).** `open_buy_long` takes `min_alpha_out`. The call is refused with `SlippageExceeded` if the buy returns less.
7. **Same-block order and dissolution (FILL-IN 7; the order is restated by FILL-IN 32).** Buying longs were after borrows in the expiry queue. Since decision 40 the two kinds share one lane of end windows and end in the order of their sets and tickets. At dissolution the share uses the same formula as a borrow, and the lifted TAO is deducted from the share even though the holder never received it. The event is `LongSettledOnDissolution`.
8. **Open fee (FILL-IN 8).** The alpha buy pays the normal swap fee, like a holder's own trade. It is not fee-free.

Fill-ins of both sides of the pallet:

9. **The start-up step writes only what is missing (FILL-IN 9).** Jacob decided on 2026-12-04 to drop the storage-version gate and to run the start-up step at every runtime upgrade (`SPEC-v2.3.md`, update 30). The step has seven values: the three switches, `ShortParams`, `LongParams`, `LendingParams` and the work budgets. Each value has its own check. It is written only if its storage key is missing, and a stored value is never read back or replaced. The step writes no version and touches no other storage. Why: a per-value check needs no marker, so it also repairs a chain where only some values are stored. A test runs the step twice on a chain with changed settings, switches on and open positions, and compares every stored key and value of the pallet.

10. **Where the start-of-block pool comes from (FILL-IN 10).** The block hook of the pallet records the pool TAO, the pool alpha and the spot price of every live subnet, first thing in every block. That is after the chain's own block step (emission), before any extrinsic and before lending's own trades of the block. The checks of an open read the record of their own block and no other.
    * Why the hook and not "at the first use in a block": a pump can be the extrinsic before the open, so the first use comes after it.
    * The record is made only while a switch of the pallet is on. A chain with every switch off pays three storage reads a block. With a switch on it pays about 8 reads and 1 write for each subnet.
    * In the block in which the first switch is turned on there is no record. No position opens in that block. The open is refused with the "disabled" error of its side. Positions open from the next block. Why: a record made by the switch call itself could be a pumped pool.
    * A subnet being dissolved gets no record, and its record is removed with its other lending books.
    * The weight of the record is the database weight of its reads and writes. It is not a measurement.
11. **The cap of the shorts on the start-of-block pool (FILL-IN 11; moot since `SPEC-v2.3.md` update 37 removed the cap).** The cap was `ShortProceedsTotal + P_new ≤ share × T_after`, with `T_after` the live pool TAO after the short's own sale. It is now the pool TAO of the start of the block less `P_new`. Why: it keeps "after its own sale" and reads nothing live. Two shorts of one block are both counted in `ShortProceedsTotal`, and each is held to the same start-of-block pool.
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
    * **An expiry** (superseded by decision 42: there is no expiry) was refused: nothing of it was kept, not its interest sale either. The event `CollateralReturnRefused { who, netuid, hotkey }` reports it. The long stays open and leaves the expiry index. It keeps paying interest on its own grid, and the chain tries the default again at each of its scheduled charges. The holder can close it once a hotkey can take the collateral.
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
    * Two events were new: `CollateralReturnedToOwnerHotkey` and `CollateralReturnRefused`. `CollateralReturnRefused` is removed by decision 42. No error is new: a refused close reports `HotKeyAccountNotExists` of pallet-subtensor.

Fill-ins of the random schedule (decision 40; `SPEC-v2.3.md` update 34). Words: a **window** is the run of blocks in which a position fires once. A position's **ticket** is its place on a circle of 2^64 places for one window. A block's **draw** is the place its parent hash points at. An **arc** is the part of the circle that fires at a block: one part in the blocks the window has left.

26. **How the hash is mixed (FILL-IN 26).** Jacob said: the hash of the parent block, mixed with the position's id and the window.
    * The ticket of a position is the first eight bytes of `blake2_256("lending/ticket", lane, window, side, netuid, holder)`. The lane says which window it is: a charge window, or an end window of a short or of a long.
    * The draw of a block is the first eight bytes of the hash of its parent block.
    * The position fires if `(ticket − draw) mod 2^64 < floor((2^64 − 1) / blocks left)`. At the last block of a window it fires whatever the hash.
    * Why not one hash of all three for each position in each block: that is one storage read per open position per block, and the count of positions has no hard limit. With tickets, the positions of a window are stored in the order of their tickets, the positions that fire are on one arc, and the hook reads only those. Each position still fires with probability one in the blocks left, at a block no one knows before it.
    * What it costs. The ticket of a position for a window is public: it says where the position stands and nothing about its block. Two positions whose tickets are close fire in the same block more often than chance. One draw serves every window of a block, so a charge and an end in the same block are not independent.
    * The probability is exact to one part in 2^64 of the circle.
27. **The charge windows are the same for every position (FILL-IN 27).** Window `n` is the blocks `n × charge_interval_blocks` to `(n + 1) × charge_interval_blocks − 1`, counted from block zero. Why: the positions of one arc must count the same blocks left, so they must share the last block of their window. A window of each position's own, from its opening block, would put every position in a window by itself, and the hook would read them all.
28. **A position opened in the middle of a window (FILL-IN 28).** It is first charged in the next window, and after any charge the next one is in the next window. So one rule covers both, and no window has two charges of one position.
    * The first charge is between 1 and `2 × interval − 1` blocks after the open, and two charges are that far apart at the most. On average they are one interval apart. The interest does not change: it accrues per block.
    * The other choice is to let a new position take part in the rest of the window it is opened in. Then a position opened in the last blocks of a window is charged within those blocks, for a few rao.
29. **How the end window is cut (FILL-IN 29). Superseded by decision 42: there is no end window.** Jacob said: day 8, the next day of blocks, is the window, and the position is always closed by the end of day 8.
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
33. **A retry and the random end (FILL-IN 33). Superseded by decision 42: there is no end and no retry.** A short the chain could not close in its end window is overdue and has no end to come. A long whose end was refused (FILL-IN 23) has none either. Each is tried again at each of its charges, which are at random blocks. The first retry is at the next charge: it is no longer in the block of the failed end, as it was with the launch settings when both were on one grid.
34. **How longs follow the rule (FILL-IN 34). The end parts are superseded by decision 42.** Jacob named the full close of a short. For a long of either kind the end by the chain is its default (section 8), at a random block of day 8, by the same helper. Borrows and buying longs have the same duration and share one lane of end windows; shorts have their own. The charges of shorts and of longs of both kinds share one lane of charge windows.
35. **The names (FILL-IN 35).**
    * Storage: `Schedule` replaces `Due`, `NextDue` and `Expiries`. The stored field `charge_at` of a position is now `charge_by`: the last block of the window of its next charge. There is no migration: no live chain has the pallet.
    * Views: a position view reported `ends_from` and `ends_by`, the first and the last block of its end window, in place of `expires_at`. Both are removed by decision 42.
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
43. **The dump cover with no end by time (FILL-IN 43), awaiting the owner.** Decision 42 removes the end of a long, and `max_long_duration_blocks` is kept only as the horizon of the cover's interest headroom `h` (section 4).
    * Kept rather than deleted or replaced by a constant, so that the cover is unchanged by decision 42. The owner has to approve keeping it.
    * The cover's bound (section 13; invariant 3) is stated, and tested, for a long that is never repaid and is settled as a default at that horizon.
    * A long that is never repaid now stays open past the horizon and pays its interest by sales of `A`. Those sales are trades: they leave the pool's invariant as it is and burn the TAO they pay. When a charge leaves no collateral, the default puts only `α_lift` back. The pool is then not made whole by the cover; the holder has lost all of `A`. Whether to bound this (for example, by changing where interest goes) is left to the owner.

The points below continue section 19. They are not buying-long fill-ins.

29. **A missed interest sale (2026-12-04).** The alpha an interest sale or a default sells is the pool formula rounded up, with no search. Approved by Jacob on 2026-12-04: if that sale misses the TAO it was meant to raise, the miss still counts as paid and there is no second sale. The alpha offered goes into the pool. The short buy-back does not use this rule. It pays a safety margin and refuses a short fill (`SPEC-v2.3.md`, update 29).
30. **A stable subnet (2026-12-04, fill-in, awaiting Jacob).** `dump_cover` uses the same stable-subnet guard as the buy and sale estimates (`SubnetMechanism != 1`). On that subnet the cover is `ceil((L + interest) * dump_cover_bps / 10,000)`, because the swap trades one for one.
31. **`quote_close_long` does not look at the free balance (2026-12-04).** The quote reports the interest, the TAO to repay and the collateral that would come back even when the borrower has spent the borrowed TAO. The close extrinsic still refuses that call with `InsufficientBalance`.
