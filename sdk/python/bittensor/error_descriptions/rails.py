"""Canonical rails diagnostics: tUSD, the tUSD/TAO pool, and the hub that settles bridge orders."""

DESCRIPTIONS: dict[str, str] = {
    # ── Tusd ────────────────────────────────────────────────────────────
    "BelowMinimumBalance": (
        "The transfer would leave an account holding some tUSD but less than the minimum "
        "balance (`Tusd.MinBalance`, 0.01 tUSD). Send the whole balance, or leave at least the "
        "minimum on both sides."
    ),
    "BridgeUnknown": (
        "No bridge has this id. List the bridges with `btcli bridge tokens` or read `Tusd.Bridges`."
    ),
    "BridgeDisabled": (
        "The bridge is unknown or disabled: it mints nothing, releases nothing and takes no "
        "order until the admin origin enables it. Check `Tusd.Bridges` for its `enabled` flag."
    ),
    "MintCapExceeded": (
        "The mint would put the bridge over its cap on tUSD outstanding. Check "
        "`Tusd.BridgeOutstanding` against the bridge's `mint_cap`; a smaller deposit may fit."
    ),
    "MintRateLimited": (
        "The bridge has minted as much tUSD as its window allows for now. The window refills "
        "evenly over its period; retry later or deposit less."
    ),
    "RedeemExceedsOutstanding": (
        "The exit asks the bridge to release more of the stablecoin than it brought in. A bridge "
        "releases only against its own `Tusd.BridgeOutstanding`; exit less, or through another "
        "bridge."
    ),
    "PortalAlreadyRegistered": (
        "Another bridge already uses this portal address on this transport domain. Each portal "
        "belongs to one bridge; check `Tusd.BridgeByPortal`."
    ),
    "RouteIsFixed": (
        "The bridge exists, and its route (chain, transport domain, portal and stablecoin) "
        "cannot change: what the bridge has outstanding is in the vault of its portal. "
        "`Tusd.set_bridge` changes only the mint cap and the mint window of an existing "
        "bridge. A new portal is a new bridge, with a new id."
    ),
    # ── CanonicalPool ───────────────────────────────────────────────────
    "PoolDisabled": (
        "The tUSD/TAO pool is disabled: swaps and deposits wait until the admin origin enables "
        "it. Withdrawals stay open. Check `btcli pool show`."
    ),
    "NoLiquidity": (
        "The tUSD/TAO pool holds no liquidity yet, so it cannot swap. Someone must make the "
        "first deposit with `btcli pool add`."
    ),
    "SlippageExceeded": (
        "The result is worse than the minimum the caller set: fewer shares, less of an asset, "
        "or less of an order's destination. Quote again and resubmit, or raise the tolerance."
    ),
    "SwapTooLarge": (
        "The swap pays in more than the pool allows in one swap, a fraction of the reserve "
        "(`CanonicalPool.Caps.per_swap`). Split the amount into smaller swaps."
    ),
    "SwapRateLimited": (
        "Swaps in this direction have used up the pool's window "
        "(`CanonicalPool.Caps.per_window`). It refills evenly over the window; retry later."
    ),
    "ReserveTooLow": (
        "The operation would leave one of the pool's reserves below the minimum reserve "
        "(`CanonicalPool.MinReserve`). Swap or withdraw less."
    ),
    "InsufficientShares": (
        "The account does not hold that many shares of the pool. Check `btcli pool show` for "
        "its shares."
    ),
    "OracleUnavailable": (
        "The first deposit into the pool is checked against the TAO/USD price, and there is no "
        "fresh price. Check `tao_usd_price` and retry once the oracle has fed."
    ),
    "InitialPriceOutOfRange": (
        "The first deposit sets a price too far from the TAO/USD oracle price "
        "(`CanonicalPool.MaxInitialPriceDeviation`). Deposit TAO and tUSD in the ratio of the "
        "oracle price."
    ),
    "FeeOutOfRange": (
        "The swap fee is outside the allowed range, 0.05% to 1%. Set a fee within it."
    ),
    "InvalidCaps": (
        "The swap caps name a fraction of zero or a window of zero blocks. Every cap must be "
        "positive."
    ),
    # ── Rails ───────────────────────────────────────────────────────────
    "NotGateway": (
        "Only the gateway contract's account (`Rails.Gateway`) delivers orders and takes "
        "messages from the outbox. This call is not for accounts. An exit, and a payment into "
        "a bridge's budget, also fail with this while no gateway account is set: there is "
        "nobody to pay."
    ),
    "Paused": (
        "The hub of the rails is paused: it takes no order and no exit until the admin origin "
        "resumes it. Check `Rails.Paused`."
    ),
    "UnknownPortal": (
        "No bridge has this portal on this transport domain, so the hub does not take its "
        "orders. Check `Tusd.BridgeByPortal`."
    ),
    "OrderOutOfSequence": (
        "The order is not the next of its bridge: it was settled before, or an earlier order "
        "has not arrived. Check `Rails.NextOrder` for the bridge."
    ),
    "InvalidRoute": (
        "The destination is the asset the payment is made with, the zero address, or one that "
        "cannot be paid for this way. An exit from Bittensor delivers the stablecoin, "
        "canonical TAO, an alpha token or a basket token on the spoke. A validator basket is "
        "bought with the stablecoin or TAO and sold for the stablecoin, TAO or tUSD: to trade "
        "it for an alpha token, credits or another basket, sell it for TAO first."
    ),
    "Expired": (
        "The order's deadline passed before the hub could settle it, so it was refunded. "
        "Resubmit with a later deadline."
    ),
    "Unbacked": (
        "The spoke reports a burn of more canonical tokens than the hub let it mint. The hub "
        "releases nothing for it. Check `Rails.TaoSupply` or `Rails.AlphaSupply`."
    ),
    "TokenNotRegistered": (
        "The destination token is not in the registry for this spoke. List what a spoke has "
        "with `btcli bridge tokens`."
    ),
    "TaoCapExceeded": (
        "The spoke would hold more canonical TAO than its cap (`Rails.TaoCap`). Buy less, or "
        "wait until the cap is raised."
    ),
    "ReserveDust": (
        "The exit would leave the reserve behind canonical TAO with less than an account can "
        "hold. Unwrap a little less, or the whole supply."
    ),
    "MarketUnknown": (
        "The subnet has no market, so it has no alpha token. List the markets with "
        "`btcli bridge tokens`."
    ),
    "MarketExists": (
        "The subnet already has a market, or its token is already listed on this spoke. A "
        "netuid has one market."
    ),
    "MarketClosed": (
        "The market's subnet is gone. Its token can still be sold, for a share of the TAO its "
        "stake was paid out in, but not bought."
    ),
    "MarketSettling": (
        "The market's subnet is being dissolved and its stake is not paid out yet. Its token "
        "can be sold once the dissolution has finished."
    ),
    "MarketCapExceeded": (
        "The purchase would put the market's vault over its cap of alpha (`Rails.Markets`). "
        "Buy less, or wait until the cap is raised."
    ),
    "SubnetUnknown": (
        "There is no live subnet at this netuid to open a market for. The root network has "
        "no alpha token."
    ),
    "TwapUnavailable": (
        "Credits are valued at the pool's time-weighted price, and the pool does not have a "
        "full period of price history yet. Retry after `CanonicalPool.TwapPeriod` blocks."
    ),
    "OutboxFull": (
        "This bridge's queue has no place left (`Rails.MaxOutbox`): its messages in line "
        "and its order slots that are out take all of them. Anyone can call the gateway's "
        "`flush` for the bridge: each message then leaves, or is deferred if nobody pays "
        "what the transport charges for it. Deferred messages take no place in the queue."
    ),
    "NotOutboxHead": (
        "The message is not the head of its bridge's queue (`Rails.NextOutbound`). The "
        "gateway takes a bridge's messages from the head, and can also take a deferred "
        "message: one below the head that is still in `Rails.Outbox`."
    ),
    "MessagesNotFunded": (
        "The hub's messages to this bridge are not paid for. Either the admin has not set "
        "what the hub sets aside for one (`Rails.MessageReserve`), or the bridge's account "
        "does not hold that reserve for every message that has not left, for every order "
        "slot that is out, and for one more message. Anyone can pay into the account with "
        "`Rails.fund_messages`."
    ),
    "FeeAboveLimit": (
        "The gateway asked the hub for more than the hub pays for the message: more than the "
        "bridge's ceiling (`Rails.MessageCeiling`), or more than its reserve "
        "(`Rails.MessageReserve`) while the bridge's account has nothing to spare. Anyone can "
        "pay into the account (`Rails.fund_messages`), who calls the gateway's `flush` or "
        "`send` can pay the difference, or the admin raises the ceiling. This call is not "
        "for accounts."
    ),
    "CeilingBelowReserve": (
        "The most the hub pays for one message of a bridge (the ceiling) cannot be less than "
        "what it sets aside for one (the reserve). Give a ceiling at or above the reserve."
    ),
    "GatewayNotFunded": (
        "The account named as the gateway does not hold the existential deposit. Send it "
        "that much first: the hub hands the gateway only what it pays on to the transport."
    ),
    "NoSlotsToGrant": (
        "The bridge has no order slot that a message could tell its portal of. None is "
        "out (`Rails.OrderLimit` is not above `Rails.NextOrder`), and the hub can give "
        "none: the admin allows none (`Rails.MaxOrderSlots`), or the bridge's queue or "
        "account has no room for one. Pay into the account (`Rails.fund_messages`), or "
        "have the gateway send what waits. Nothing was paid."
    ),
    "NotStale": (
        "The message has not been at the head of its bridge's queue for `Rails.StaleAfter` "
        "blocks. Until then only the gateway and the admin defer it. Retry when it has "
        "waited that long."
    ),
    "TooManyOrderSlots": (
        "A bridge can have fewer order slots than its queue has places (`Rails.MaxOutbox`). "
        "The slots that are out keep their places, and one place at least must stay free, "
        "so that the hub can always send the bridge's portal its order limit. Set a "
        "smaller number."
    ),
    "ZeroReserve": (
        "The reserve of a bridge for one message cannot be zero. The reserve is the TAO that "
        "stands behind each message that has not left, and it is what bounds those messages. "
        "Set a reserve above what the transport charges for one message."
    ),
    "AboveMessageLimit": (
        "The message carries more dollars than the chain's limit for one message "
        "(`per_message` in `Rails.BridgeLimits`). The hub counts the stablecoin and tUSD at "
        "their face, and TAO at the higher of the pool's price over time and the oracle's "
        "price. Split the amount; `btcli bridge limits` shows the limit."
    ),
    "RateLimited": (
        "The hourly rate of the chain, or of a subnet that the message names, has no room for "
        "the message now (`chain_hourly` and `netuid_hourly` in `Rails.BridgeLimits`, or the "
        "subnet's own rate in `Rails.NetuidLimits`). A window gives back what it admitted "
        "evenly over one hour. Send less, or retry later; `btcli bridge limits` shows what "
        "each window admits now."
    ),
    "EscrowCapExceeded": (
        "With this deposit the chain's portals would hold more of the stablecoin for the hub "
        "than the chain's escrow cap (`escrow_cap` in `Rails.BridgeLimits`). The room comes "
        "back when the stablecoin leaves through the bridge. Deposit less, or wait for the "
        "admin origin to raise the cap."
    ),
    "PriceUnavailable": (
        "The hub has no price to count TAO in dollars with: the tUSD/TAO pool has no price "
        "over time yet, and the oracle has no fresh one. A message that carries TAO waits "
        "until one of the two exists."
    ),
    "TooManyPortals": (
        "The hub serves at most 8 bridges of one chain (`Rails.ChainPortals`): a change of the "
        "chain's limits queues a message for each of them. A ninth portal of the chain needs "
        "a runtime upgrade."
    ),
    "LockAndMintDisabled": (
        "Wrapped gamma (gamma locked on Bittensor and minted on another chain) is not in this "
        "version. `Rails.bridge_lock_gamma` keeps its call index for a later version and "
        "always fails. To pay a service from another chain, deposit the stablecoin for "
        "credits: `btcli bridge deposit --receive credits`."
    ),
    "BelowMinimumDeposit": (
        "The deposit locks less of the stablecoin than the chain's least for one deposit "
        "(`min_deposit` in `Rails.BridgeLimits`). The protocol pays to carry a deposit and its "
        "answer, so a deposit must be worth carrying. The portal refuses such a deposit before "
        "it takes the funds; the hub refunds one that arrives all the same. `btcli bridge "
        "limits` shows the least."
    ),
    "BasketUnknown": (
        "No validator basket has this id. `btcli bridge baskets` lists the baskets, or read "
        "`Rails.Baskets`."
    ),
    "BasketExists": (
        "A validator basket with this id exists already, or its token is listed on that "
        "bridge already. A basket is opened once, and its token is listed once on each bridge."
    ),
    "InvalidBasketWeights": (
        "The validators of a basket are one to eight, each once. Their weights add up to "
        "exactly one, and each weight is within that validator's largest share. The list keeps "
        "every validator at which the basket has stake: give a validator that leaves the weight "
        "zero, and a rebalance moves its stake out and drops it. A validator at which the "
        "basket has nothing can be left out, as the old hotkey of a validator that took a new "
        "one."
    ),
    "NotARootValidator": (
        "A validator that has a weight in the basket is not registered on the root network. "
        "A basket stakes TAO on root: check the hotkey with `btcli root list`."
    ),
    "BasketFull": (
        "The caps of the basket's validators leave no room for this purchase: each validator "
        "has a largest share of the basket and a most TAO. The order is refunded. Buy less, or "
        "buy later. `btcli bridge baskets` shows what each validator holds."
    ),
    "BasketCapExceeded": (
        "The purchase would take the basket above its cap in TAO (`Rails.set_basket_cap`), or "
        "the tokens of the basket on this chain above the chain's cap for one basket "
        "(`basket_cap` in `Rails.BridgeLimits`). The order is refunded. Buy less, or buy later."
    ),
    "RebalanceTooSoon": (
        "The basket was rebalanced, or opened, less than one basket period ago "
        "(`Rails.BasketPeriod`, one day). Anyone can rebalance it after that."
    ),
    "RebalanceSlippage": (
        "The rebalance would lose more than 0.5% of what it moves, so it changed nothing. A "
        "move of stake on root loses nothing: look at what changed in root staking before "
        "you try again."
    ),
    "BasketImpaired": (
        "The validators of the basket hold less stake for it than the hub left there. "
        "Something outside the hub moved the stake: a validator that swaps its hotkey takes "
        "the stake to the new hotkey. The basket takes no order, harvest or rebalance until "
        "the hub follows the validator to the hotkey that holds the stake: it sees the new "
        "hotkey at the validator's uid on root within a few blocks. Orders are refunded in "
        "the meantime, and nothing is lost."
    ),
    "BasketAccountInUse": (
        "The account that would stake for a basket with this id stakes somewhere already: "
        "someone sent stake to it before the chain protected the hub's accounts. Every sale "
        "of the basket would read that stake. The hub opens the basket under another id."
    ),
    "BasketClosed": (
        "The basket takes no purchase: its validator left root, root keeps the validator "
        "out of the bridge (`Rails.BasketBlocklist`), or the basket holds stake at several "
        "validators. Its shares still sell. The order is refunded."
    ),
    "HarvestTooSmall": (
        "The claim would bring the basket less than the least for a harvest "
        "(`Rails.MinHarvest`), so nothing changed. A claim uses up all that the basket "
        "earned at the validator and pays nothing for the parts that are too small to "
        "sell: a small claim would leave much of it with the validator's other stakers. "
        "Harvest again when the basket has earned more there. "
        "`BetaBasketRuntimeApi.get_basket_claim_preview` with the basket's account shows "
        "what a claim would bring now."
    ),
}
