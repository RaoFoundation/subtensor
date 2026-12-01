"""Chain error descriptions declared (first) by the `Lending` pallet."""

from __future__ import annotations

DESCRIPTIONS: dict[str, str] = {
    "AlphaSupplyCap": (
        "Opening or increasing the short would mint alpha past the subnet's 21,000,000 alpha "
        "supply cap. Compare the subnet's alpha issuance plus the requested `q` with the cap "
        "and reduce `q`."
    ),
    "BelowMinNotional": (
        "The position's notional, its alpha size valued at the subnet's slow price, would be "
        "below "
        "`min_notional` in `Lending.LendingParamsStore`. Open a larger position, or close the "
        "position in full instead of leaving a remainder below the minimum."
    ),
    "CloseInsolvent": (
        "Closing the long would not repay its debt: the TAO from selling its alpha plus its "
        "collateral is less than the TAO it lifted from the pool. Add collateral with "
        "`add_long_collateral` before closing."
    ),
    "CoverageNotMet": (
        "The short's collateral and sale proceeds together are below its cover, `cover_bps` "
        "times the larger of its sale proceeds and its alpha valued at the slow price, on "
        "an open or increase, or for the part that a partial close leaves. Read the least "
        "collateral from `LendingRuntimeApi.quote_open_short` or `quote_increase_short` "
        "(`min_collateral`) and bring at least that much, or reduce `q`."
    ),
    "DissolutionInProgress": (
        "The subnet is being dissolved, so no short on it can be opened, increased, closed "
        "or given collateral: from the moment the subnet is flagged until its cleanup ends, "
        "the dissolution alone settles its shorts. An open short is settled at the "
        "dissolution rate and what is left of its collateral, proceeds and deposit is "
        "returned to the coldkey; no call is needed. `Lending.DissolvingSubnets` has an "
        "entry for the subnet while this lasts."
    ),
    "InsufficientFunds": (
        "The short's proceeds and collateral together cannot pay for buying back the alpha "
        "being closed. Compare `cost` from `LendingRuntimeApi.quote_close_short` with the "
        "position's `collateral` and proceeds in `Lending.Positions`; add collateral with "
        "`add_collateral` or close a smaller amount."
    ),
    "InvalidAmount": (
        "A size, amount or quoted value is zero, or a close asks for more than the position "
        "holds. Pass a non-zero amount, and for a close no more than the position's alpha in "
        "`Lending.Positions`."
    ),
    "InvalidParams": (
        "A root parameter update (`set_lending_params`, `set_short_params`, "
        "`set_long_params` or `set_dereg_params`) violates a bound or a cross-check between "
        "the parameter groups, so nothing was written. Compare each field with its allowed "
        "range and with the related fields of the live groups from "
        "`LendingRuntimeApi.params`."
    ),
    "LiftCapExceeded": (
        "The long would take this block's total lifted TAO past `lift_cap_bps` of the "
        "subnet's pool. Reduce `lift` or retry in a later block."
    ),
    "LongCoverageNotMet": (
        "The long's collateral is below its coverage need, on an open or increase, or for "
        "the part that a partial close leaves. Bring more collateral or reduce `lift`."
    ),
    "LongOpenLimit": (
        "The long would take this block's net lifted TAO on the subnet past `open_limit_bps` "
        "of its pool. Reduce `lift` or retry in a later block."
    ),
    "LongsDisabled": (
        "Long positions are switched off: `Lending.LongsEnabled` is false, so `open_long` "
        "and `increase_long` are refused. Existing positions can still be closed. Check "
        "`longs_enabled` in `LendingRuntimeApi.params`."
    ),
    "NoPosition": (
        "The coldkey holds no position on this side of the subnet. Check `Lending.Positions` "
        "for (coldkey, netuid, side), or list the coldkey's positions with "
        "`LendingRuntimeApi.positions_of`; when signing through a proxy, the position "
        "belongs to the real account."
    ),
    "OpenImpactTooHigh": (
        "The short would take this block's net minted alpha on the subnet past "
        "`open_limit_bps` of its pool. Reduce `q` or retry in a later block."
    ),
    "OppositeSideOpen": (
        "The coldkey already holds a position on the other side of this subnet, and a "
        "holder may have only one side per subnet. Close the existing position first."
    ),
    "PoolTooShallow": (
        "The subnet's TAO reserve is below `min_pool_tao` in `Lending.LendingParamsStore`, "
        "now or after the trade, so positions cannot be opened or increased there. Compare "
        "`pool_tao` from `LendingRuntimeApi.market` with `min_pool_tao`."
    ),
    "PoolAlphaExceedsOutside": (
        "The mint would leave more alpha in the subnet's pool (`SubnetAlphaIn`) than outside "
        "it (`SubnetAlphaOut`), on a subnet registered before the refund deployment, whose "
        "dissolution pays its holders by the legacy rule. Mint less; the room is "
        "`SubnetAlphaOut - SubnetAlphaIn`."
    ),
    "PositionExists": (
        "The coldkey already holds a position on this side of the subnet. Use "
        "`increase_short` or `increase_long` to grow it instead of opening another."
    ),
    "QuoteMismatch": (
        "The pool moved a different amount than the quote the lending pallet checked its "
        "gates against, so the call was rolled back. This is an internal consistency check; "
        "retry the call."
    ),
    "ShortNotStuck": (
        "Root's `force_settle_short` named a short that is not held in the dissolution's "
        "retry list (`Lending.SettlementRetry` has no entry for this subnet and coldkey). "
        "Only a short whose settlement has failed can be forced; check the subnet and coldkey."
    ),
    "ShortingDisabled": (
        "Short positions are switched off: `Lending.IsShortingEnabled` is false, so "
        "`open_short` and `increase_short` are refused. Open shorts can still be closed and "
        "given collateral. Check `is_shorting_enabled` in `LendingRuntimeApi.params`."
    ),
    "SlippageExceeded": (
        "The trade's price moved past the caller's bound: an open or increase would pay out "
        "less than `min_tao_out` (or `min_alpha_out` for a long), or a close would cost more "
        "than `max_tao_in`. Re-quote with `LendingRuntimeApi.quote_open_short`, "
        "`quote_increase_short` or `quote_close_short` and resubmit with a bound that "
        "matches the current price."
    ),
    "SpotBelowFloor": (
        "The mint's own sale would leave the subnet's spot price below the floor the mint "
        "stores: `floor_discount_bps` under the lowest slow price of any other subnet. A "
        "short would then owe more per alpha at deregistration than the alpha sells for. "
        "Mint less, or retry when the price is higher; `quote_open_short` reports the "
        "`floor` and the `spot_after`."
    ),
    "SpotBelowSlowPrice": (
        "The mint's own sale would leave the subnet's spot price further below its slow "
        "price than `spot_gap_bps` allows (15% at launch). Mint less, or retry once the spot "
        "price has recovered or the slow price has followed it down; the market read shows "
        "`spot` and `slow`."
    ),
    "SubnetIsPruneCandidate": (
        "The subnet is the one deregistration would take now (the lowest slow price among "
        "the subnets past their immunity period), so no short can be opened or increased on "
        "it. Closing a short and adding collateral stay available. Use another subnet, or "
        "retry once this one is no longer the candidate."
    ),
    "SubnetNotInEmission": (
        "The subnet is not in the emission set (it currently receives no share of the block "
        "emission), so a short cannot be opened or increased there. Closing a short and "
        "adding collateral stay available. Use a subnet that receives emission, or retry "
        "once this one does."
    ),
    "SwappedOutThisBlock": (
        "A coldkey swap moved away a position this coldkey opened in the current block, so "
        "the coldkey cannot open another position until the next block. Retry in the next "
        "block."
    ),
    "TooManyLongPositions": (
        "The subnet already has `max_long_positions_per_subnet` long positions "
        "(`Lending.LongPositionCount`). Wait for a long to close, or use another subnet."
    ),
    "TooManyPositions": (
        "The coldkey already holds the maximum of 32 lending positions "
        "(`Lending.HolderPositions`). Close a position before opening another."
    ),
}
