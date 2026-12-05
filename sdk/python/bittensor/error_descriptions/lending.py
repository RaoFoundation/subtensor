"""Chain error descriptions declared (first) by the `Lending` pallet."""

from __future__ import annotations

DESCRIPTIONS: dict[str, str] = {
    "ShortingDisabled": (
        "`open_short` was called while the `Lending.IsShortingEnabled` switch is off. Root "
        "sets it with `set_is_shorting_enabled`. Only new opens stop: an open short still "
        "closes, pays interest, expires and settles. Longs have their own switch. "
        "`btcli lending params` shows both switches. The error also comes in the block in "
        "which root turned on the first switch of the pallet: the chain has no record of "
        "the pool at the start of that block, which the checks of an open read. Retry in "
        "the next block."
    ),
    "BuyLongingDisabled": (
        "`open_buy_long` was called while the `Lending.IsBuyLongingEnabled` switch is off. "
        "Root sets it with `set_is_buy_longing_enabled`. Only new opens stop: an open "
        "buying long still closes, pays interest, expires and settles. Shorts and "
        "borrows have their own switches. `btcli lending params` shows the switches. The "
        "error also comes in the block in which root turned on the first switch of the "
        "pallet: the chain has no record of the pool at the start of that block. Retry "
        "in the next block."
    ),
    "LongingDisabled": (
        "`open_long` was called while the `Lending.IsLongingEnabled` switch is off. Root "
        "sets it with `set_is_longing_enabled`. Only new opens stop: an open long still "
        "closes, pays interest, expires and settles. Shorts and buying longs have their "
        "own switches. `btcli lending params` shows the switches. The error also comes in "
        "the block in which root turned on the first switch of the pallet: the chain has "
        "no record of the pool at the start of that block. Retry in the next block."
    ),
    "DissolutionInProgress": (
        "The subnet is being dissolved (`SubtensorModule.SubnetState` is `PendingDissolution` "
        "or `Dissolving`). From that flag on, the dissolution alone settles the subnet's "
        "shorts and longs, so none opens or closes. Wait for the `ShortSettledOnDissolution` "
        "or `LongSettledOnDissolution` event of the position."
    ),
    "SubnetNotInEmission": (
        "`open_short`, `open_long` or `open_buy_long` targets a subnet the coinbase does not "
        "emit to now: it "
        "does not exist, it has no first emission block, its subtoken is disabled, or its "
        "registrations are closed. Check `FirstEmissionBlockNumber`, `SubtokenEnabled` and "
        "`NetworkRegistrationAllowed` of the subnet. `btcli lending market --netuid N` says "
        "whether positions can open on a subnet."
    ),
    "PositionExists": (
        "The caller already has a position of this side on this subnet. A coldkey holds at "
        "most one short, one long and one buying long per subnet. Read `Lending.Positions` "
        "(shorts), `Lending.LongPositions` (longs) or `Lending.BuyLongPositions` (buying "
        "longs) for the subnet and the coldkey, or list them with "
        "`btcli lending positions`. Close the position before opening another one of the "
        "same side."
    ),
    "TooManyPositions": (
        "The caller already holds the most positions one coldkey may hold, shorts and longs "
        "together: the `Lending.MaxPositionsPerHolder` constant. Read "
        "`Lending.HolderPositions` for the coldkey, or list its positions with "
        "`btcli lending positions`, and close a position first."
    ),
    "NoPosition": (
        "`close_short`, `close_long`, `close_buy_long` or a close quote names a subnet on "
        "which the caller has no open position of that side. Read `Lending.Positions` "
        "(shorts), `Lending.LongPositions` (longs) or `Lending.BuyLongPositions` (buying "
        "longs) for the subnet and the coldkey, or list them with "
        "`btcli lending positions`. A position that expired, defaulted or was settled at a "
        "dissolution is already removed."
    ),
    "InvalidAmount": (
        "An amount is zero or too large for the pool: the alpha `q` of `open_short` is zero, "
        "the `lifted_tao` of `open_long` or `open_buy_long` is zero, or the lift would take "
        "all of the pool's "
        "TAO or alpha. Pass a value above zero, in rao, and below the pool's reserves."
    ),
    "AlphaSupplyCap": (
        "The mint of `open_short` would take the subnet's alpha issuance past 21,000,000 "
        "alpha. Compare `q` with the room left under the cap (`SubnetAlphaIn` plus "
        "`SubnetAlphaOut` plus the protocol alpha) and open a smaller short."
    ),
    "SlippageExceeded": (
        "The trade is worse than the caller's bound. For `open_short`, the sale of the minted "
        "alpha pays less than `min_tao_out`. For `close_short`, the buy-back of the alpha "
        "costs more than `max_tao_in`, or the pool cannot sell that much alpha at any price. "
        "Call the `quote_open_short` or `quote_close_short` runtime API for the current "
        "amounts and set the bound from them. `btcli lending short open` and `short close` "
        "set it from the quote and `--rate-tolerance`; retry, or pass a larger tolerance. "
        "For `open_buy_long`, the buy returns less alpha than `min_alpha_out`; the "
        "`quote_open_buy_long` runtime API gives the alpha the buy returns now."
    ),
    "BelowMinNotional": (
        "The position is too small. For a short, `q` times the pool's spot price at the "
        "start of the block is below `min_notional` of `Lending.LendingParamsStore`; a buy "
        "earlier in the same block does not raise that price. The `quote_open_short` "
        "runtime API gives the size as `notional`, on the pool as it is when the quote "
        "runs. For a long, `lifted_tao` is below `min_notional`. Open a larger position."
    ),
    "ShortInterestCapExceeded": (
        "The open would take the proceeds of the subnet's open shorts "
        "(`Lending.ShortProceedsTotal`) past `max_short_share_bps` of the pool's TAO at the "
        "start of the block, less the proceeds of this short. A buy earlier in the same "
        "block does not add room. The `market` runtime API gives the room left as "
        "`cap_room`, and `btcli lending market --netuid N` shows it. Open a smaller short "
        "or wait for other shorts to end."
    ),
    "LongInterestCapExceeded": (
        "The open would take the lifted TAO of the subnet's open longs and buying longs "
        "(`Lending.LongLiftTotal`) past `max_long_share_bps` of the pool's TAO after the "
        "lift. The open must be within the cap on the pool as it was at the start of the "
        "block and on the pool as it is now, so a buy earlier in the same block adds no "
        "room. The `market` runtime API gives the room left on the pool now as "
        "`long_cap_room`, and `btcli lending market --netuid N` shows it. Lift less TAO or "
        "wait for other longs to end."
    ),
    "CoverageNotMet": (
        "The cover of the open is not met. For a short, the collateral plus the sale "
        "proceeds are below `cover_bps` (4 times by default) of the larger of the proceeds "
        "and `q` times the pool's spot price at the start of the block; the "
        "`quote_open_short` runtime API gives `min_collateral` for a given `q`. For a long, "
        "the cover counts alpha: `collateral_alpha` plus the alpha the lift takes out of "
        "the pool is below the dump cover of `lifted_tao`. The dump cover is the alpha that "
        "makes the pool whole if the lifted TAO never comes back and all the subnet's "
        "alpha is sold into the pool, plus the alpha that pays the most interest the long "
        "can owe; `dump_cover_bps` scales it. The open must meet the cover on the pool as "
        "it was at the start of the block and on the pool as it is now. A buying long "
        "needs the same cover; the alpha its buy adds does not count. The "
        "`quote_open_long` and `quote_open_buy_long` runtime APIs give the "
        "two sides as `lifted_alpha` and `required_alpha`: the open needs "
        "`collateral_alpha + lifted_alpha >= required_alpha`. The cover moves with the pool "
        "between the quote and the block of the open. `btcli lending short open`, "
        "`borrow open` and `long open` therefore lock a cushion on top of what the quote "
        "needs: enough for a move of up to `--rate-tolerance` (5% unless set). A larger "
        "move still rejects the open. Retry, pass a larger `--rate-tolerance`, or set "
        "your own amount with `--collateral`. A call that passes the bare minimum of "
        "the quote as its collateral fails on any move against it."
    ),
    "InsufficientStake": (
        "`open_long` or `open_buy_long` names a hotkey on which the caller has less free "
        "alpha stake on this "
        "subnet than `collateral_alpha`. Stake that a conviction lock or a miner collateral "
        "holds does not count. Check the coldkey's stake on the hotkey and the subnet, e.g. "
        "via `btcli stake list`, and name less alpha or stake more first."
    ),
    "CloseInsolvent": (
        "The short cannot pay for its close: its proceeds and collateral cannot pay for the "
        "buy-back of its alpha at the current pool price. A close is paid from the locked TAO "
        "only, never from the free balance, and it is all or nothing, so the short stays open "
        "until the price falls enough or its collateral runs out. The buy-back price "
        "includes a safety margin on the rounded-up pool cost. Once the chain has tried to "
        "close it, at a random block of the day after its longest duration, it pays "
        "the highest rate, and the chain tries the full close again at each interest charge, "
        "until the close can be paid or the short defaults. Collateral is fixed at the open "
        "and cannot be added. A buying long fails with this error at its close when all "
        "its locked alpha would sell for less than the TAO it borrowed, or when the pool "
        "takes only a part of that sale: the buying long stays open until the price rises "
        "enough or it defaults. A borrow (`close_long`) never fails with this error."
    ),
    "BuyBackUnderfilled": (
        "The short's buy-back paid the rounded-up pool cost plus its safety margin, and "
        "the swap still returned less alpha than the short owes. The close is refused and "
        "nothing is kept: the position, the locked TAO and the pool are unchanged. Retry "
        "the close. Alpha above the amount owed is not returned to the holder; it stays "
        "in the pool."
    ),
    "InvalidParams": (
        "A root parameter call (`set_short_params`, `set_long_params`, `set_lending_params` "
        "or `set_work_budgets`) carries a value outside its bounds, a rate cap below "
        "`apr_bps`, or a work budget of zero. Nothing was written. Check each field against "
        "the bounds in `docs/lending/SPEC-v2.3.md`, section 12, and "
        "`docs/lending/SPEC-longs.md`, section 14."
    ),
}
