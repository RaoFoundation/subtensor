"""Chain error descriptions declared (first) by the `Lending` pallet."""

from __future__ import annotations

DESCRIPTIONS: dict[str, str] = {
    "ShortingDisabled": (
        "`open_short` was called while the `Lending.IsShortingEnabled` switch is off. Root "
        "sets it with `set_is_shorting_enabled`. Only new opens stop: an open short still "
        "closes, takes collateral, pays interest, expires and settles."
    ),
    "DissolutionInProgress": (
        "The subnet is being dissolved (`SubtensorModule.SubnetState` is `PendingDissolution` "
        "or `Dissolving`). From that flag on, the dissolution alone settles the subnet's "
        "shorts, so none opens, closes or takes collateral. Wait for the "
        "`ShortSettledOnDissolution` event of the position."
    ),
    "SubnetNotInEmission": (
        "`open_short` targets a subnet the coinbase does not emit to now: it does not exist, "
        "it has no first emission block, its subtoken is disabled, or its registrations are "
        "closed. Check `FirstEmissionBlockNumber`, `SubtokenEnabled` and "
        "`NetworkRegistrationAllowed` of the subnet."
    ),
    "PositionExists": (
        "The caller already has a short on this subnet, and a coldkey holds one short per "
        "subnet. Read `Lending.Positions` for the subnet and the coldkey. Close the short "
        "before opening another one."
    ),
    "TooManyPositions": (
        "The caller already holds the most shorts one coldkey may hold, the "
        "`Lending.MaxPositionsPerHolder` constant. Read `Lending.HolderPositions` for the "
        "coldkey and close a short first."
    ),
    "NoPosition": (
        "`add_collateral`, `close_short` or a close quote names a subnet on which the caller "
        "has no open short. Read `Lending.Positions` for the subnet and the coldkey. A short "
        "that expired, defaulted or was settled at a dissolution is already removed."
    ),
    "InvalidAmount": (
        "An amount is zero: the alpha `q` of `open_short` or the `amount` of "
        "`add_collateral`. Pass a value above zero, in rao."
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
        "amounts and set the bound from them."
    ),
    "BelowMinNotional": (
        "The short is too small: `q` times the pool's spot price, read before the short's "
        "own sale, is below `min_notional` of `Lending.LendingParamsStore`. The "
        "`quote_open_short` runtime API gives the size as `notional`. Open a larger `q`."
    ),
    "ShortInterestCapExceeded": (
        "The open would take the proceeds of the subnet's open shorts "
        "(`Lending.ShortProceedsTotal`) past `max_short_share_bps` of the pool's live TAO "
        "after the sale. The `market` runtime API gives the room left as `cap_room`. Open a "
        "smaller short or wait for other shorts to end."
    ),
    "CoverageNotMet": (
        "The collateral plus the sale proceeds are below the cover: `cover_bps` (4 times by "
        "default) of the larger of the proceeds and `q` times the pool's spot price, read "
        "before the short's own sale. The `quote_open_short` runtime API gives "
        "`min_collateral` for a given `q`. Pass at least that much collateral."
    ),
    "CloseInsolvent": (
        "The proceeds and collateral of the short cannot pay for the buy-back of its alpha at "
        "the current pool price. Add collateral with `add_collateral` and close again, or "
        "leave the short to its expiry, which buys back what its funds can."
    ),
    "InvalidParams": (
        "A root parameter call (`set_short_params`, `set_lending_params` or "
        "`set_work_budgets`) carries a value outside its bounds, a rate cap below "
        "`apr_bps`, or a work budget of zero. Nothing was written. Check each field against "
        "the bounds in `docs/lending/SPEC-v2.3.md`, section 12."
    ),
}
