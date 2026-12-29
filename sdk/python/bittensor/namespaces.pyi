"""Typed surface of the read namespaces. GENERATED — DO NOT EDIT.

Generated from the read registry by ``python -m codegen.emit_namespaces``;
``python -m codegen.check --namespaces`` gates drift in CI. The runtime
implementation lives in ``namespaces.py`` (curated methods + a ``__getattr__``
that dispatches any registry read).
"""


from typing import Any, Optional
from .balance import Balance
from .metagraph import CommitmentEncoding, Metagraph, NeuronCommitment
from .reads.delegation import DelegateInfo, DelegatedStake
from .reads.identity import ChannelCommitment, Commitment
from .reads.neurons import Neuron
from .reads.prices import SwapQuote
from .reads.staking import StakePosition, StakeValuation
from .reads.subnets import SubnetEmissionWeights, SubnetInfo, SubnetLifecycleState

class _ReadNamespace:
    def __init__(self, view: Any) -> None: ...

class Balances(_ReadNamespace):
    """Free-TAO balances, plus every "Accounts & keys" read (multisig, proxies, ...)."""

    async def get(self, address: str, block: Optional[int] = None) -> Balance:
        """Free TAO balance of a coldkey address."""

    async def get_many(self, addresses: list[str], block: Optional[int] = None) -> dict[str, Balance]:
        """Free TAO balance for several coldkey addresses in one batched request."""

    async def existential_deposit(self) -> Balance:
        """Minimum balance an account must keep to stay alive."""

    async def balance(self, coldkey_ss58: str, *, block: Optional[int] = None) -> Balance:
        """Free TAO balance of a coldkey address."""

    async def balances(self, coldkey_ss58s: list[str], *, block: Optional[int] = None) -> dict[str, Balance]:
        """Free TAO balance for several coldkey addresses in one batched request."""

    async def coldkey_swap_announcement(self, coldkey_ss58: str, *, block: Optional[int] = None) -> Optional[dict]:
        """A coldkey's swap state (execute block, new-key hash, dispute, recovery lock), or None.

        This is the `swap-check` status: `ColdkeySwapAnnouncements` stores the block
        at which the swap becomes executable and the BlakeTwo256 hash committed to.
        `import_source_policies` is the V2 policy snapshot committed with the
        destination: True or False for V2, None for a legacy announcement. The hash,
        snapshot and dispute state are read at the same block.
        `recovery_locked` is true after root `reset_coldkey_swap_keep_locked` (stored
        dispute block 0): new announcements are closed, so the coldkey stays locked until
        root fully resets it.
        """

    async def multisig(self, account_ss58: str, call_hash: str, *, block: Optional[int] = None) -> Optional[dict]:
        """A pending multisig operation (opening timepoint, approvals, depositor), or None."""

    async def proxies(self, coldkey_ss58: str, *, block: Optional[int] = None) -> dict:
        """Proxy delegations of an account: who may sign on its behalf, and the reserved deposit."""

    async def proxy_announcements(self, delegate_ss58: str, *, block: Optional[int] = None) -> dict:
        """Pending delayed-proxy announcements made by a delegate, plus reserved deposit."""

class Chain(_ReadNamespace):
    """Chain-level reads: time, block metadata, global limits."""

    async def block_info(self, block: int) -> Optional[dict]:
        """A block's hash, timestamp, and extrinsics (as module.function summaries).

        Programmatic callers wanting the fully decoded extrinsics and raw header
        should use `client.block_info()` instead.
        """

    async def block_time(self, *, block: Optional[int] = None) -> float:
        """Seconds per block, detected from the chain (12.0 mainnet, 0.25 fast-blocks)."""

    async def is_fast_blocks(self, *, block: Optional[int] = None) -> bool:
        """Whether the chain runs fast blocks (0.25s slots, local/e2e testing mode)."""

    async def mev_shield_next_key(self, *, block: Optional[int] = None) -> Optional[str]:
        """The MEV Shield ML-KEM-768 public key (0x-hex) used to encrypt shielded txs, or None."""

    async def timestamp(self, *, block: Optional[int] = None) -> dict:
        """Current chain time (from the Timestamp pallet) and the block it was read at."""

    async def tx_rate_limit(self, *, block: Optional[int] = None) -> int:
        """Global transaction rate limit in blocks."""

class Collateral(_ReadNamespace):
    """Miner registration collateral."""

    async def collateral_policy(self, netuid: int, *, block: Optional[int] = None) -> dict:
        """A subnet's collateral configuration.

        `lock_share` is the fraction of the registration price locked as
        collateral instead of burned (0 disables collateral); `drain_ratio` is
        the alpha released per alpha of hotkey emission earned, snapshot per
        miner at registration.
        """

    async def miner_collateral(self, netuid: int, hotkey_ss58: str, coldkey_ss58: str | None = None, *, block: Optional[int] = None) -> Optional[dict]:
        """A `(hotkey, coldkey)` stake position's standing collateral, or None.

        Collateral is keyed by hotkey + coldkey so nominators on the same hotkey are
        never charged for the owner's bond. When `coldkey_ss58` is omitted, the
        hotkey owner is used.

        `locked_alpha` is non-withdrawable stake released through earned emission
        (miner incentive and validator dividends) at `drain_ratio` alpha per alpha
        earned; `min_locked_alpha` is the miner-set floor the lock self-maintains
        around (the drain stops at it and emission fills any shortfall);
        `earned_alpha` is lifetime emission since the collateral entry existed.
        Derived: `headroom_alpha` (draining portion above the floor),
        `shortfall_alpha` (capture in progress below the floor), and
        `releasable_work_alpha` (emission still needed to release the headroom).
        The lock survives deregistration and is credited on re-registration.
        """

    async def subnet_collateral(self, netuid: int, *, block: Optional[int] = None) -> list[dict]:
        """Every `(hotkey, coldkey)` position with standing collateral on a subnet.

        The list validator code reads to enforce a per-machine collateral
        requirement: each record carries the locked amount, the miner's
        self-maintained floor, the drain-ratio snapshot, and the hotkey's current
        `uid` (None when the hotkey is deregistered but its collateral persists) —
        ready to join against the metagraph when scoring.
        """

class Delegation(_ReadNamespace):
    """Delegate info, delegated stake, and child/parent hotkey relations."""

    async def childkey_threshold_suspended(self, hotkey_ss58: str, *, block: Optional[int] = None) -> bool:
        """Whether a parent hotkey's child relations are currently inert.

        The chain re-checks a parent's total stake against the childkey stake
        threshold (`StakeThreshold`) whenever that stake changes. A parent that
        has dropped below it is flagged here: its `children` and `parents` rows
        stay stored, but stake inheritance and dividend routing ignore them on
        every subnet the parent does not own. The flag clears on its own once the
        parent's stake meets the threshold again.
        """

    async def children(self, hotkey_ss58: str, netuid: int, *, block: Optional[int] = None) -> list[tuple[int, str]]:
        """Child hotkeys of a parent on a subnet, as (proportion, child_ss58) pairs.

        Proportions are u64-normalized fractions of the parent's stake, where
        u64::MAX means 100%. This is the stored relation set; while the parent is
        below the childkey stake threshold (see `childkey_threshold_suspended`)
        the chain treats these edges as inert on every subnet the parent does
        not own.
        """

    async def delegate(self, hotkey_ss58: str, *, block: Optional[int] = None) -> Optional[DelegateInfo]:
        """Delegate info for one hotkey, or None if it is not a delegate."""

    async def delegate_take(self, hotkey_ss58: str, *, block: Optional[int] = None) -> dict:
        """A hotkey's delegate take (emission fraction it keeps) with the allowed min/max.

        `take`, `min`, and `max` are fractions in 0..1; `take_u16` is the raw
        on-chain u16 value.
        """

    async def delegated(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[DelegatedStake]:
        """Every nomination a coldkey holds: (delegate, netuid, stake) per position.

        Each `stake` is denominated in the subnet's own currency: subnet alpha, or
        TAO when netuid is 0.
        """

    async def delegates(self, *, block: Optional[int] = None) -> list[DelegateInfo]:
        """Every delegate hotkey on the network, with take and registrations."""

    async def is_delegate(self, hotkey_ss58: str, *, block: Optional[int] = None) -> bool:
        """Whether a hotkey is a delegate."""

    async def parents(self, hotkey_ss58: str, netuid: int, *, block: Optional[int] = None) -> list[tuple[int, str]]:
        """Parent hotkeys of a child on a subnet, as (proportion, parent_ss58) pairs.

        Proportions are u64-normalized fractions of the parent's stake, where
        u64::MAX means 100%. This is the stored relation set; a parent that is
        below the childkey stake threshold (see `childkey_threshold_suspended`)
        contributes nothing to the child until it qualifies again, unless it
        owns the subnet.
        """

    async def pending_children(self, hotkey_ss58: str, netuid: int, *, block: Optional[int] = None) -> dict:
        """Proposed child hotkeys of a parent still in cooldown, and when they apply.

        `set_children` normally does not take effect immediately: the proposal is
        parked here until `cooldown_block`, then promoted to the finalized set
        that the `children` read returns. On subnets whose subtoken is not yet
        enabled the cooldown is skipped and children apply immediately, so
        nothing lingers here. `children` is (proportion, child_ss58) pairs with
        u64-normalized proportions, matching the `children` read.
        """

class Epochs(_ReadNamespace):
    """Epoch timing: blocks since/until steps, epoch status."""

    async def blocks_since_last_step(self, netuid: int, *, block: Optional[int] = None) -> int:
        """Blocks since the subnet's last epoch step ran."""

    async def blocks_since_last_update(self, netuid: int, uid: int, mechid: int = 0, *, block: Optional[int] = None) -> Optional[int]:
        """Blocks since a neuron last set or committed weights on a subnet mechanism, or None.

        On commit-reveal subnets LastUpdate is bumped at commit time, not when
        the weights are revealed and applied. None means the subnet has no
        LastUpdate vector or the uid does not exist. The standard "is this
        validator still setting weights" health check.
        """

    async def blocks_until_next_epoch(self, netuid: int, *, block: Optional[int] = None) -> Optional[int]:
        """Blocks until the subnet's next epoch fires, or None if tempo is 0.

        Derived from the chain's own `next_epoch_start_block` at one pinned block.
        The actual fire can shift by a few blocks (per-block epoch cap defers,
        owner triggers pull earlier) — to act on the epoch itself, use
        `client.wait_for_epoch()`.
        """

    async def epoch_status(self, netuid: int, *, block: Optional[int] = None) -> dict:
        """Where a subnet is in its epoch cycle, in one block-pinned read.

        Bundles tempo, the last epoch run, the chain-computed next start block, and
        the remaining blocks/seconds (seconds use the chain's detected block time,
        so they are correct on fast-blocks chains too). `pending_epoch_at` is the
        block of an owner-triggered epoch, or None when none is pending.
        """

    async def next_epoch_start_block(self, netuid: int, *, block: Optional[int] = None) -> Optional[int]:
        """Block at which the subnet's next epoch is expected to fire, or None if tempo is 0.

        Chain-computed: `LastEpochBlock + tempo`, pulled earlier by any pending
        owner-triggered epoch. This is the source of truth — the epoch schedule is
        stateful, so the legacy client-side modular formula is wrong on subnets
        whose tempo changed or whose owner triggered an epoch.
        """

class Gamma(_ReadNamespace):
    """Gamma deposits, balances, mint quotes, and the TAO/USD price."""

    async def gamma_balances(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[dict]:
        """The gamma a coldkey holds on no hotkey, on every subnet where it holds some.

        Each has its `netuid` and `balance_gamma` as an exact decimal string. A balance is sent
        with `transfer_gamma` and spent once moved to a deposit with `deposit_gamma`. A runtime
        before 498 holds none.
        """

    async def gamma_deposit(self, netuid: int, hotkey_ss58: str, *, block: Optional[int] = None) -> Optional[dict]:
        """The gamma deposit at a hotkey on a subnet, or None.

        Its `netuid`, `hotkey`, `coldkey`, and `balance_gamma`,
        `daily_spend_cap_gamma` and `spendable_gamma` as exact decimal strings of
        gamma. A `daily_spend_cap_gamma` of None is no cap, and "0" pauses the
        deposit. `spendable_gamma` is the balance within what its daily spend cap
        allows now, or 0 when that is below 0.1 gamma and short of the balance.
        """

    async def gamma_deposits(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[dict]:
        """Every gamma deposit of a coldkey, on every subnet."""

    async def gamma_spent(self, netuid: int, service_hotkey_ss58: str, hotkey_ss58: str, *, block: Optional[int] = None) -> str:
        """The gamma a hotkey has spent at a service on a subnet, as an exact decimal string.

        It only grows, until the subnet is dissolved, which clears it. A service crediting spends
        reads it at a finalized block:
        `(await client.at(await client.finalized_block())).gamma.gamma_spent(...)`.
        """

    async def quote_mint_gamma(self, netuid: int, amount_tao: float, *, block: Optional[int] = None) -> dict:
        """The alpha burned, its TAO value, and the gamma `mint_gamma` would mint now.

        Raises the chain error that stops the mint, such as `TaoUsdPriceUnavailable`
        when the TAO/USD price is missing or stale, or `AmountTooLow` below 0.1 gamma.
        """

    async def quote_mint_gamma_with_stake(self, netuid: int, amount_alpha: float, *, block: Optional[int] = None) -> dict:
        """The alpha burned, its TAO value, and the gamma `mint_gamma_with_stake` would mint now.

        Raises the chain error that stops the mint, such as `TaoUsdPriceUnavailable`
        when the TAO/USD price is missing or stale, or `AmountTooLow` below 0.1 gamma.
        """

    async def tao_usd_price(self, *, block: Optional[int] = None) -> dict:
        """The TAO/USD price oracle, its last feed, and the accepted price at this block.

        The accepted price falls to the feed at once and rises toward it by at most
        0.0066% (66 ppm) of itself per block, and mints value TAO at it. Minting needs a
        feed at most 300 blocks old, so no new mint succeeds once `blocks_since_last_feed`
        exceeds 300.
        """

class Hyperparameters(_ReadNamespace):
    """Per-subnet hyperparameter scalars (difficulty, immunity period, ...)."""

    async def difficulty(self, netuid: int, *, block: Optional[int] = None) -> int:
        """Current PoW registration difficulty for a subnet."""

    async def immunity_period(self, netuid: int, *, block: Optional[int] = None) -> int:
        """Blocks a newly registered neuron is immune from deregistration."""

    async def max_weight_limit(self, netuid: int, *, block: Optional[int] = None) -> int:
        """Normalized-fraction cap on any single weight: after the chain normalizes the submitted vector, no weight may exceed max_weight_limit/65535 of the total. Not a raw u16 ceiling per weight."""

    async def min_allowed_weights(self, netuid: int, *, block: Optional[int] = None) -> int:
        """Minimum number of weights a validator must set on a subnet. A pure self-weight (a single entry pointing at the caller's own uid) bypasses the minimum, and the subnet owner bypasses validator-permit rules."""

    async def reveal_period(self, netuid: int, *, block: Optional[int] = None) -> int:
        """Commit-reveal reveal window, in epochs, for a subnet."""

    async def subnet_emission_enabled(self, netuid: int, *, block: Optional[int] = None) -> int:
        """Root-controlled pool-side TAO emission flag for a subnet (1 = enabled). New registrations start enabled. When 0, the subnet earns no TAO emission share even while subnet_is_active is true; only root can flip it (see the set_subnet_emission_enabled intent)."""

    async def subnet_gamma_emission_whitelisted(self, netuid: int, *, block: Optional[int] = None) -> int:
        """Root-controlled gamma emission whitelist flag for a subnet (1 = whitelisted); other subnets' gamma shares may name it only while it is set (see the set_subnet_gamma_emission_whitelisted intent)."""

    async def weights_rate_limit(self, netuid: int, *, block: Optional[int] = None) -> int:
        """Blocks a hotkey must wait between weight sets on a subnet."""

class Identity(_ReadNamespace):
    """On-chain identities and commitments."""

    async def channel_commitment(self, netuid: int, mechid: int = 0, channel: int = 0, hotkey_ss58: Optional[str] = None, *, block: Optional[int] = None) -> Optional[ChannelCommitment]:
        """One hotkey's independent channel commitment, or None when absent.

        Reads the v2 runtime API and decodes the returned SCALE registration. On a
        node without v2, reads the equivalent channel storage instead; both paths
        distinguish this target from the legacy `commitment` read. The `revealed`
        list reports plaintext and reveal blocks even after the active record is removed.
        """

    async def commit_burn(self, netuid: int, mechid: int = 0, channel: int = 0, *, block: Optional[int] = None) -> Optional[dict]:
        """Live decayed channel burn price and its stored configuration.

        `burn` is the price a commitment would pay now, or None when the burn is
        disabled/unconfigured. The runtime API returns no record when disabled, so
        this read also inspects `CommitBurnConfig` to show `enabled` and the other
        parameters. Direct storage readers should not treat stored `burn` as live:
        decay is lazy; this read's `price_is_decayed` marks the runtime quote.
        """

    async def commitment(self, netuid: int, hotkey_ss58: str, *, block: Optional[int] = None) -> Optional[Commitment]:
        """The commitment a hotkey has published on a subnet, or None."""

    async def commitments(self, netuid: int, revealed_encoding: str = 'raw', *, block: Optional[int] = None) -> list[dict]:
        """Every commitment on a subnet, newest first: hotkey, uid, content, block, age, reveal state.

        One row per hotkey that has (or had) a commitment — including sealed
        timelocked payloads waiting on drand (`status` `sealed`), terminal
        on-chain reveal failures retained for audit (`status` `failed`), and
        fully-revealed ones whose live storage entry the chain already dropped.
        `commitment` is the currently visible content: the plaintext, or the
        latest chain-decrypted payload; null while sealed or failed.
        """

    async def hotkey_identities(self, hotkey_ss58s: list[str], *, block: Optional[int] = None) -> dict[str, dict]:
        """On-chain identities for hotkeys (via each hotkey's owner coldkey), keyed by hotkey."""

    async def identity(self, coldkey_ss58: str, *, block: Optional[int] = None) -> Optional[dict]:
        """The on-chain identity of a coldkey (name, links, description), or None."""

    async def revealed_commitment(self, netuid: int, hotkey_ss58: str, *, block: Optional[int] = None) -> Any:
        """The revealed (timelock-decrypted) commitment for a hotkey on a subnet, or None."""

class Leasing(_ReadNamespace):
    """Leases and crowdloans."""

    async def crowdloan(self, crowdloan_id: int, *, block: Optional[int] = None) -> Optional[dict]:
        """A crowdloan's state (creator, deposit, raised, cap, end, target/call), or None.

        Amounts are TAO; `end` is the block number at which contributions close.
        """

    async def crowdloan_contributors(self, crowdloan_id: int, *, block: Optional[int] = None) -> list[dict]:
        """Contributors and amounts for a crowdloan, with amounts in TAO."""

    async def crowdloans(self, *, block: Optional[int] = None) -> list[dict]:
        """All crowdloans on chain (id and summary fields)."""

    async def lease(self, lease_id: int, *, block: Optional[int] = None) -> Optional[dict]:
        """A subnet lease by id (beneficiary, emissions share, end block, netuid, cost), or None.

        `emissions_share` is a percentage from 0 to 100; `end_block` is None for a
        perpetual lease.
        """

    async def leases(self, *, block: Optional[int] = None) -> list[dict]:
        """Every subnet lease on the network."""

class Lending(_ReadNamespace):
    """Lending: the switches and parameters, markets, shorts, longs, and quotes."""

    async def buy_long_position(self, netuid: int, coldkey_ss58: str, *, block: Optional[int] = None) -> Optional[dict]:
        """The buying long a coldkey holds on a subnet, or None.

        A coldkey holds at most one buying long on a subnet. `amount_tao` is the TAO
        the pool lent and the open spent on alpha; the close puts it back by a sale
        of locked alpha. `collateral_alpha` is the alpha locked: the alpha taken
        from the stake on `hotkey` and the alpha the open bought, less the alpha
        sold for interest. `collateral_value_tao` is what the pool would pay for it
        now. `lifted_alpha` is the alpha taken out of the pool with the TAO, which
        the close puts back. `rate_bps` is its yearly rate now, in bps. `opened_at`,
        `charge_by`, `ends_from` and `ends_by` are block numbers. The next interest
        charge is at a random block, at the latest `charge_by`. A buying long that
        is not closed before `ends_from` defaults at a random block from there to
        `ends_by`.
        """

    async def buy_long_positions(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[dict]:
        """Every buying long a coldkey holds. Each is as `buy_long_position` gives it."""

    async def lending_market(self, netuid: int, *, block: Optional[int] = None) -> Optional[dict]:
        """A subnet's lending market: its pool, what is borrowed, the room left, and the rates.

        None when the subnet does not exist. Positions open only on non-root,
        dynamic-mechanism subnets that are not dissolving. `in_emission_set` reports
        whether the chain emits to the subnet; it is not an admission requirement.

        - `pool_tao`, `pool_alpha` and `spot_price` (TAO per alpha): the subnet pool now.
        - `staker_yield_bps`: the short-side yearly yield as lending reads it, in bps:
          `X_short × root_proportion` (default `X_short = 2`).
        - `long_staker_yield_bps`: the long-side yearly yield, in bps:
          `X_long × root_proportion` (default `X_long = 2`).
        - Shorts: `short_base_rate_bps` (the yearly util-scaled short rate before
          per-position stretch: floor base scaled linearly by open-interest
          utilisation of the short cap up to `rate_cap_bps`), `short_alpha_owed`
          (the alpha the open shorts owe), `short_proceeds_tao` (the TAO their sales
          paid), `short_room_tao` (the most proceeds one more short can add under the
          cap) and `residual_alpha` (minted alpha that defaulted shorts did not buy
          back).
        - Longs: `long_base_rate_bps`, `long_borrowed_tao` (the TAO the open longs
          borrowed) and `long_room_tao` (the most TAO one more long can borrow under
          the cap).
        """

    async def lending_params(self, *, block: Optional[int] = None) -> dict:
        """Whether shorts and longs may open, and every lending parameter in force.

        `shorting_enabled`, `longing_enabled` (borrows) and `buy_longing_enabled`
        (buying longs) are the three root switches. A switch stops new opens only:
        open positions still close, pay interest and expire. `short_funding` is how
        new shorts are funded: `lift` (out of the pool, the default) or `mint`. Open
        shorts keep the kind they opened with.

        The parameter groups, with rates and shares in basis points (bps; 10,000 bps
        are 100%) and durations in blocks:

        - `short`: `cover_bps` (the collateral and the proceeds of a short must reach
          this multiple of its size), `max_short_share_bps` (the proceeds of a
          subnet's shorts may be at most this share of its pool TAO) and
          `max_short_duration_blocks` (a short expires after it).
        - `long`: `dump_cover_bps` (the scale of a long's cover; 0 turns the cover
          check off), `max_long_share_bps` (the TAO a subnet's longs borrow may be at
          most this share of its pool TAO), `max_long_duration_blocks`, `apr_bps`
          (the base yearly rate) and `rate_cap_bps` (no long rate is above it).
          Borrows and buying longs share this group.
        - `lending`: `min_notional_tao` (the smallest position) and
          `charge_interval_blocks` (the blocks between two interest charges) are
          shared. `apr_bps` and `rate_cap_bps` are the independent short settings.
          `yield_margin_bps` is retained for compatibility but ignored by both sides.
          Each side's base is its APR or that side's staker yield
          (`X × root_proportion`), whichever is higher, capped by that side's cap.
          `short_yield_per_root_proportion` and `long_yield_per_root_proportion` are
          the sudo-settable multipliers `X_short` and `X_long` (default 2).
          A change of a parameter is live at once.
        """

    async def long_position(self, netuid: int, coldkey_ss58: str, *, block: Optional[int] = None) -> Optional[dict]:
        """The long a coldkey holds on a subnet, or None.

        A coldkey holds at most one long on a subnet. `amount_tao` is the TAO the long
        borrowed; the close repays it. `collateral_alpha` is the alpha locked from the
        stake on `hotkey`; interest is paid by sales of it, so it falls, and the close
        returns the rest to that stake. `collateral_value_tao` is what the pool would
        pay for the collateral now. `lifted_alpha` is the alpha taken out of the pool
        with the TAO, which the close puts back. `rate_bps` is its yearly rate now, in
        bps. `opened_at`, `charge_by`, `ends_from` and `ends_by` are block numbers.
        The next interest charge is at a random block, at the latest `charge_by`. A
        long that is not closed before `ends_from` defaults at a random block from
        there to `ends_by`.
        """

    async def long_positions(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[dict]:
        """Every long a coldkey holds, on every subnet. Each is as `long_position` gives it."""

    async def quote_close_buy_long(self, netuid: int, coldkey_ss58: str, *, block: Optional[int] = None) -> dict:
        """What closing a coldkey's buying long would do now.

        `interest_tao` is the interest the close settles first, and
        `interest_alpha_sold` is the locked alpha it would sell to pay it.
        `repay_tao` is the borrowed TAO the close puts back into the pool, and
        `repay_alpha_sold` is the locked alpha it would sell for it. No TAO is taken
        from the free balance. `collateral_returned_alpha` is the alpha that goes to
        the holder's stake. `lifted_alpha` is the alpha the close puts back into the
        pool.

        Raises the chain error that stops the close, such as `NoPosition`, or
        `CloseInsolvent` when the locked alpha does not sell for the borrowed TAO.
        """

    async def quote_close_long(self, netuid: int, coldkey_ss58: str, *, block: Optional[int] = None) -> dict:
        """What closing a coldkey's long would do now.

        `interest_tao` is the interest the close settles first, and
        `interest_alpha_sold` is the collateral it would sell to pay it. `repay_tao`
        is the borrowed TAO the close takes from the holder's free balance.
        `collateral_returned_alpha` is the collateral that goes back to the holder's
        stake. `lifted_alpha` is the alpha the close puts back into the pool.

        Raises the chain error that stops the close, such as `NoPosition`. A close
        of a long is never stopped by its interest.
        """

    async def quote_close_short(self, netuid: int, coldkey_ss58: str, *, block: Optional[int] = None) -> dict:
        """What closing a coldkey's short would do now.

        `interest_tao` is the interest the close settles first, from the collateral;
        it is burned.
        `buyback_cost_tao` is what buying the owed alpha back would cost.
        `refund_tao` is what the holder would get back: the collateral and the
        proceeds, less the interest and the cost.

        Raises the chain error that stops the close, such as `NoPosition` or
        `CloseInsolvent` (the position cannot pay for the buy-back).
        """

    async def quote_open_buy_long(self, netuid: int, amount_tao: float, collateral_alpha: float = 0.0, *, block: Optional[int] = None) -> dict:
        """What a buying long that borrows `amount_tao` would do now.

        `bought_alpha` is the alpha the borrowed TAO would buy from the pool, swap
        fee included; the open locks it with the collateral. `lifted_alpha` is the
        alpha the chain takes out of the pool with the TAO. `required_alpha` is what
        the collateral and the lifted alpha together must reach (the cover): 0 when
        the cover check is off, None when no collateral covers this amount. The
        bought alpha does not count towards the cover. `min_collateral_alpha` is a
        collateral that meets the cover now (None when none does). `covered` says
        whether `collateral_alpha` meets it.

        Raises the chain error that stops the open, such as `BuyLongingDisabled`,
        `SubnetNotInEmission`, `BelowMinNotional` or `LongInterestCapExceeded`.
        """

    async def quote_open_long(self, netuid: int, amount_tao: float, collateral_alpha: float = 0.0, *, block: Optional[int] = None) -> dict:
        """What a long that borrows `amount_tao` would do now, and the collateral it needs.

        `lifted_alpha` is the alpha the chain takes out of the pool with the TAO, so
        that the price does not move. `required_alpha` is what the collateral and the
        lifted alpha together must reach (the cover): 0 when the cover check is off,
        None when no collateral covers this amount. `min_collateral_alpha` is a
        collateral that meets the cover now (None when none does). `covered` says
        whether `collateral_alpha` meets it. The cover moves with the pool, so lock
        more than the minimum.

        Raises the chain error that stops the open, such as `LongingDisabled`,
        `SubnetNotInEmission`, `BelowMinNotional` or `LongInterestCapExceeded`.
        """

    async def quote_open_short(self, netuid: int, amount_alpha: float, *, block: Optional[int] = None) -> dict:
        """What a short of `amount_alpha` would do now, and the collateral it needs.

        `proceeds_tao` is the TAO the sale of the alpha would pay. `debt_value_tao` is
        the alpha at the spot price before the sale. `cover_tao` is what the
        collateral and the proceeds together must reach, and `min_collateral_tao` is
        the least collateral that meets it now. The cover moves with the price, so
        lock more than the minimum.

        Raises the chain error that stops the open, such as `ShortingDisabled`,
        `SubnetNotInEmission`, `BelowMinNotional` or `ShortInterestCapExceeded`.
        """

    async def short_position(self, netuid: int, coldkey_ss58: str, *, block: Optional[int] = None) -> Optional[dict]:
        """The short a coldkey holds on a subnet, or None.

        A coldkey holds at most one short on a subnet. `kind` is `lift` (the alpha it
        sold was lifted out of the pool with `lifted_tao` of TAO, which custody holds
        for the pool and every end returns) or `mint` (the alpha was minted).
        `amount_alpha` is the alpha the short owes. `proceeds_tao` (the TAO its sale
        paid) and `collateral_tao` are locked in the `custody` account; interest is
        taken from the collateral, so it falls. The interest is burned as TAO; it does
        not touch the pool and does not lower `amount_alpha`. `debt_value_tao` is the
        alpha owed at the spot price now. `rate_bps` is its yearly rate now, in bps.
        `opened_at`, `charge_by`, `ends_from` and `ends_by` are block numbers. The next
        interest charge is at a random block, at the latest `charge_by`; no one knows
        the block ahead of time. The chain does not end the short before `ends_from`.
        From that block to `ends_by`, at a random block, the chain closes the short in
        full with no price bound, if the locked TAO can pay for the whole buy-back. If
        it cannot, the short is force-settled in that same block as a default: interest
        is charged, the locked TAO buys back what it can, the rest of the alpha is
        written off, and the position is removed.
        """

    async def short_positions(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[dict]:
        """Every short a coldkey holds, on every subnet. Each is as `short_position` gives it."""

class Locks(_ReadNamespace):
    """Stake locks and conviction."""

    async def accepts_locked_alpha(self, coldkey_ss58: str, *, block: Optional[int] = None) -> bool:
        """Whether a coldkey accepts incoming locked alpha transfers.

        Coldkeys reject locked alpha by default; the pallet's
        `set_reject_locked_alpha(false)` sets bit 0 of the coldkey's
        `AccountFlags` to opt in.
        """

    async def coldkey_lock(self, coldkey_ss58: str, netuid: int, *, block: Optional[int] = None) -> Optional[dict]:
        """Lock state for a coldkey on a subnet, or None if no lock exists.

        `locked_alpha` is denominated in the subnet's alpha and rolled forward
        (decayed) to the current block; `is_perpetual` locks do not decay.
        """

    async def hotkey_conviction(self, hotkey_ss58: str, netuid: int, *, block: Optional[int] = None) -> dict:
        """Conviction metrics for a hotkey on a subnet.

        Returns `conviction_alpha` denominated in the subnet's alpha, rolled
        forward to the current block.
        """

    async def locks_for_coldkey(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[dict]:
        """Every lock a coldkey holds (one per subnet), rolled forward to now."""

    async def locks_for_hotkey(self, hotkey_ss58: str, netuid: int, *, block: Optional[int] = None) -> list[dict]:
        """Every coldkey's lock targeting a hotkey on a subnet, rolled forward to now.

        The reverse of `locks_for_coldkey`: scans the `LockingColdkeys`
        reverse index for the coldkeys with a non-zero lock pointed at the
        hotkey, then loads each lock record. This is the target-side view — a
        subnet owner can see which coldkeys are building conviction toward a
        hotkey, not just the locks their own coldkey created.
        """

    async def most_convicted_hotkey(self, netuid: int, *, block: Optional[int] = None) -> Optional[str]:
        """Hotkey with the highest conviction on a subnet, if any."""

    async def subnet_convictions(self, netuid: int, *, block: Optional[int] = None) -> dict:
        """Every hotkey with locked stake on a subnet, rolled forward to now.

        Per hotkey: locked mass, conviction, and the estimated blocks until its
        own conviction strictly exceeds 18% of the subnet's eligible alpha.
        Eligible alpha is `SubnetAlphaOut - SubnetProtocolAlpha - AlphaBurned`
        (saturating at zero). `change_subnet_owner_if_needed` reassigns
        ownership when the subnet is at least ~1 year old (2,629,800 blocks) and
        the highest-conviction hotkey holds more than 18% of eligible alpha on
        its own, at which point that hotkey's coldkey becomes the subnet owner.
        The gate measures a single hotkey — exactly 18% is not enough — so
        `leader_hotkey` and `leader_blocks_to_threshold` describe the current
        conviction leader's standing against the gate, while the subnet-wide
        `total_conviction_alpha` is reported for context only and never gates
        the takeover. Projections assume the lock rates and alpha accounting
        stay constant.
        """

class Neurons(_ReadNamespace):
    """Neuron listings and registration lookups, plus every "Neurons & registration" read."""

    async def all(self, netuid: int, block: Optional[int] = None, *, lite: bool = True) -> list[Neuron]:
        """Every neuron on a subnet in ONE runtime-API call (the metagraph fast path).

        ``lite=True`` (default) omits per-neuron weights/bonds, which is far
        smaller and what almost every caller wants.
        """

    async def associated_evm_key(self, netuid: int, uid: int, *, block: Optional[int] = None) -> Optional[dict]:
        """The EVM address associated with a neuron (by netuid + uid) and the block it was set."""

    async def hotkey_owner(self, hotkey_ss58: str, *, block: Optional[int] = None) -> Optional[str]:
        """The coldkey that owns a hotkey, or None if unowned."""

    async def netuids_for_hotkey(self, hotkey_ss58: str, *, block: Optional[int] = None) -> list[int]:
        """Every subnet a hotkey is registered on, as a sorted list of netuids."""

    async def neurons(self, netuid: int, lite: bool = True, *, block: Optional[int] = None) -> list[Neuron]:
        """Every neuron on a subnet in ONE runtime-API call (the metagraph fast path).

        `lite=true` (the default) omits per-neuron weights/bonds, which is far
        smaller and what almost every caller wants.
        """

    async def owned_hotkeys(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[str]:
        """Every hotkey owned by a coldkey (the reverse of `hotkey_owner`)."""

    async def uid(self, hotkey_ss58: str, netuid: int, *, block: Optional[int] = None) -> Optional[int]:
        """UID of a hotkey on a subnet, or None if not registered there."""

class Prices(_ReadNamespace):
    """Alpha prices and stake/unstake swap quotes."""

    async def alpha_price(self, netuid: int, *, block: Optional[int] = None) -> dict:
        """Current spot alpha price for a subnet, as TAO per alpha."""

    async def alpha_prices(self, *, block: Optional[int] = None) -> dict[int, float]:
        """Spot alpha price for every subnet, as TAO per alpha keyed by netuid."""

    async def quote_stake(self, netuid: int, amount_tao: float, *, block: Optional[int] = None) -> SwapQuote:
        """Simulate staking `amount_tao` TAO into a subnet: alpha out, fee, and slippage.

        Use this to compute a safe `limit_price_rao` for the `add_stake_limit` intent.
        """

    async def quote_unstake(self, netuid: int, amount_alpha: float, *, block: Optional[int] = None) -> SwapQuote:
        """Simulate unstaking `amount_alpha` alpha from a subnet: TAO out, fee, and slippage."""

class Rails(_ReadNamespace):
    """tUSD, the tUSD/TAO pool, canonical tokens, and bridge orders."""

    async def bridge_limits(self, bridge: int, netuid: Optional[int] = None, basket: Optional[int] = None, *, block: Optional[int] = None) -> dict:
        """The limits on what the bridges of one chain carry, in dollars, and what is left.

        The limits belong to the chain of `bridge` and are shared by every bridge
        of that chain. The hub's admin sets them (`Rails.set_bridge_limits`), and
        each portal keeps a copy of `version` so that it can refuse a deposit
        before it takes the funds.

        `escrow_cap` is the most of the stablecoin that the chain's portals may
        hold for the hub, and `escrow` what they hold now. `min_deposit` is the
        least and `per_message` the most that one deposit locks; `per_message`
        also bounds every other message. `chain_hourly` is the hourly rate of the
        chain and `netuid_hourly` that of each subnet, for each direction.
        `basket_hourly` is the hourly rate of each validator basket, and
        `basket_cap` the most that the tokens of one basket on the chain may be
        worth. `room_in` and `room_out` are what the chain's windows admit now: a
        window gives back what it admitted evenly over one hour. With `netuid`,
        the record also has the subnet's rate (`subnet_hourly`, its own or the one
        of every subnet) and what its windows admit now. With `basket`, it has
        what the windows of that basket admit now.

        Amounts are exact decimal strings in dollars. The hub counts the
        stablecoin and tUSD at their face, and TAO at the higher of the pool's
        price over time and the oracle's price. A sale for the stablecoin counts
        on the way out at no less than it pays.
        """

    async def bridge_order(self, bridge: int, nonce: int, *, block: Optional[int] = None) -> dict:
        """What became of an order that a portal sent to the hub.

        `status` is `pending` (the hub has not taken it yet), `settled`,
        `refunded` (the portal returns what it took; `error` says why),
        `rejected`, `skipped`, or `unknown` when the hub has taken the order but
        no longer keeps its receipt. `amount_out` is what a settled order
        delivered, with 9 decimals, and `block` where the hub disposed of it.
        """

    async def bridges(self, *, block: Optional[int] = None) -> list[dict]:
        """Every bridge that may mint tUSD: its chain, portal, caps and what it has outstanding.

        `outstanding_tusd` is the tUSD the bridge minted and has not burned: the
        stablecoin its vault must hold. `mint_cap_tusd` bounds it. `tao_supply`
        and `tao_cap` are the canonical TAO on the bridge's chain and its cap.

        `order_limit`, `order_slots` and `max_order_slots` say how many orders the
        bridge's chain may send. The portal on the other chain sends the orders
        whose number is below `order_limit`, and no other. `next_order` is the
        number of the next order that the hub takes, so `order_slots`, the
        difference, counts the order slots that are out. A slot is the hub's
        promise to answer one order: it keeps a place in the bridge's queue for
        the answer. The hub raises the limit so that up to `max_order_slots` are
        out, as far as the queue has room, and never lowers it. Anyone can have
        the hub send the limit alone (`Rails.grant_slots`).

        `messages_waiting` counts the hub's messages to the bridge's chain that
        are not delivered yet; a relayer delivers each once the bridge validators
        signed it.
        """

    async def canonical_pool(self, *, block: Optional[int] = None) -> dict:
        """The canonical tUSD/TAO pool: a Liquidity Book of price bins.

        `price_usd` is the price of the active bin, tUSD per TAO, and `twap_usd`
        the price averaged over the last period, which values credits; `twap_usd`
        is None until the pool has a full period of history. `bin_step` is the
        step between two bins' prices, as a fraction. `base_fee` is the swap fee
        when the price is calm; a variable part grows with volatility. One swap
        may pay in at most `max_swap_fraction` of the value of the reserve it
        buys from, and each direction at most `window_fraction` of it over
        `window_blocks` blocks.
        """

    async def credits_spent(self, netuid: int, service_hotkey_ss58: str, chain_id: int, payer_address: str, *, block: Optional[int] = None) -> str:
        """The gamma that payments through the rails spent at a service for a payer.

        The payer is an address on one chain: the chain id and the address
        together. The same address on another chain is another payer, with a total
        of its own: a contract wallet at an address on one chain says nothing about
        who controls that address on another.

        An exact decimal string. It only grows, until the subnet is dissolved. A
        service credits a payer by the growth of this total, read at a finalized
        block.
        """

    async def pool_shares(self, coldkey_ss58: str, *, block: Optional[int] = None) -> dict:
        """An account's liquidity in the canonical pool and what it redeems now.

        The pool keeps liquidity in bins of one price each. `bins` lists the bins
        where the account has shares; `tao` and `tusd` are what all of them
        redeem now, which grows with the swap fees the pool earns.
        """

    async def quote_pool_swap(self, sell: str, amount: float, *, block: Optional[int] = None) -> dict:
        """What a swap in the canonical pool would pay now, after its fee.

        `receive` is in the other asset: tUSD as an exact decimal string when TAO
        is sold, TAO when tUSD is sold. The pool's caps can still refuse a swap of
        this size; `swap_pool` reports that when it plans the call.
        """

    async def rails_baskets(self, bridge: Optional[int] = None, *, block: Optional[int] = None) -> list[dict]:
        """The validator baskets: TAO staked on root at a root validator, as a bridge lists them.

        The hub opens a basket for each validator on root, with all its stake at
        that validator, named "beta" and the validator's identity. A basket's
        token on another chain is one share of it. `rate` is the TAO that one
        share is worth now: it grows as the stake earns, and the number of shares
        stands still. `held` is what the basket holds, staked and idle, and `cap`
        the most it may hold after a purchase. `token` is its token on the
        bridge's chain, if it is listed there.

        `status` says what the basket takes on the bridge: `open` (purchases and
        sales), `sales_only` (its validator left root or is held back), `full`
        (it holds its cap), `impaired` (its stake moved; it takes nothing until the
        hub follows its validator) or `not_listed`.

        `validators` lists each validator with its identity's `name`, its `weight`
        and what is `staked` there. Amounts are exact decimal strings in TAO.
        """

    async def rails_markets(self, bridge: Optional[int] = None, *, block: Optional[int] = None) -> list[dict]:
        """The subnets' alpha tokens that a bridge lists, and what their markets take.

        The hub opens a market by itself for each subnet that qualifies, and lists
        its token on every bridge. `status` is `open` (purchases and sales),
        `sales_only` (the subnet's pool is too thin, or it is held back) or
        `winding_down` (the subnet was dissolved: holders sell what is left).
        `rate` is the alpha that one token is worth now, or None while the market
        winds down. `netuid` is the market's id, which the spokes know it by;
        `subnet` is the netuid of its subnet. They differ for a netuid that was
        registered again: its new subnet has a market of another id.
        """

    async def rails_tokens(self, *, block: Optional[int] = None) -> list[dict]:
        """The registry of canonical tokens: which contract on which chain stands for which asset.

        One row per bridge and asset. `asset` is `stable`, `tao`, `alpha` or
        `basket`, with the subnet of an alpha token in `netuid` and the id of a
        validator basket in `basket`. For an alpha token, `rate` is the alpha that
        one token is worth now; for a basket token, the TAO. `supply` is the tokens
        outstanding on that bridge's chain. A token never rebases: its rate grows.
        `rate` is None once the subnet was dissolved and the token only redeems
        TAO.
        """

    async def tusd_balance(self, coldkey_ss58: str, *, block: Optional[int] = None) -> str:
        """The tUSD an account holds, as an exact decimal string.

        tUSD is the chain's dollar: bridges mint it one for one against a
        stablecoin they lock on another chain.
        """

class Staking(_ReadNamespace):
    """Stake amounts and positions, plus every "Staking" read."""

    async def get(self, coldkey_ss58: str, hotkey_ss58: str, netuid: int, block: Optional[int] = None) -> Balance:
        """Alpha staked by a coldkey to a hotkey on a subnet (TAO when netuid is 0)."""

    async def positions(self, coldkey_ss58: str, block: Optional[int] = None) -> list[StakePosition]:
        """Every stake position held by a coldkey, across all hotkeys and subnets."""

    async def auto_stake(self, coldkey_ss58: str, netuid: int, *, block: Optional[int] = None) -> Optional[str]:
        """The hotkey a coldkey auto-stakes its rewards to on a subnet, or None if unset."""

    async def auto_stake_all(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[dict]:
        """Every auto-stake destination configured for a coldkey.

        One entry per subnet where a destination hotkey is set; subnets with no
        entry have auto-stake unset.
        """

    async def basket_position(self, hotkey_ss58: str, coldkey_ss58: str, *, block: Optional[int] = None) -> Optional[dict]:
        """A staker's beta token position in one validator's basket.

        `beta` is the staker's beta token balance — the product-facing number:
        it never moves with market prices, only grows as root dividends accrue
        and shrinks when you claim. One beta is 10^9 raw chain units and had a
        par value of τ1 at fund inception, so `beta_price_tao` (fund NAV over
        outstanding beta) tracks the fund's performance from 1.0. `value_tao`
        is the realizable TAO a claim would pay right now — exactly what
        `claim_root_with_hotkey` would redeem; `spot_value_tao` marks the
        same slice at spot prices (display only). Returns `None` when the
        staker holds no beta there.
        """

    async def basket_redeem_preview(self, hotkey_ss58: str, coldkey_ss58: str, shares_raw: Optional[int] = None, *, block: Optional[int] = None) -> Optional[dict]:
        """What `redeem_basket` would pay to free TAO for a slice of one validator's basket.

        Computed under a rolled-back runtime transaction using the same dust rules as
        `redeem_basket`. Excludes separately owed deferred dividends and ignores
        `RootClaimableThreshold`. Omit `shares_raw` (`None`) for all owed shares.
        Returns `None` when the holder has no owed shares, requested zero or more than owed,
        or the fund cannot be valued.
        """

    async def basket_trading_status(self, hotkey_ss58: str, *, block: Optional[int] = None) -> dict:
        """A validator's `swap_basket` trading status: gates and the turnover bucket.

        `enabled` is the network-wide gate, `frozen` the per-hotkey governance freeze.
        The turnover budget is a token bucket: `budget_tao` is its capacity
        (`BasketDailyTurnoverCap` share of the fund's guarded NAV — each holding at
        the lower of its realizable value and its slow-moving-price value, so a
        pumped pool cannot enlarge it), `remaining_tao` what a trade right
        now could push through the fund, `used_tao` the difference, and the bucket
        refills by `refill_per_block_tao` every block (`budget_tao / refill_blocks`,
        a full refill over the configured `refill_blocks`, 7200 by default).
        """

    async def root_basket_owed(self, coldkey_ss58: str, *, block: Optional[int] = None) -> Balance:
        """Total TAO a coldkey would realize by claiming its root dividends now.

        Marks the coldkey's accrued basket entitlement across every validator it
        root-stakes to at current pool prices (the same slippage-aware valuation
        the chain uses to size redemptions). This is the "pending TAO" figure
        behind coldkey-wide `claim_root`; for a per-validator breakdown use
        `root_basket_owed_breakdown` before `claim_root_with_hotkey`.
        Per-validator amounts below the claim threshold are still included here
        even though a claim would skip them.
        """

    async def root_basket_owed_breakdown(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[dict]:
        """A coldkey's pending root dividends, itemized per validator hotkey.

        For each hotkey the coldkey stakes to: the TAO its accrued entitlement
        would realize if claimed now with `claim_root_with_hotkey`. Zero-owed
        validators are omitted. Use this to pick a validator before claiming.
        """

    async def root_basket_portfolio(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[dict]:
        """A coldkey's basket portfolio: beta tokens held per validator, with values.

        One `basket_position` record per validator on which the coldkey holds
        beta, sorted by `value_tao` descending. `beta` is the stable holding
        count (grows with accruals, shrinks with claims), and `value_tao` is
        what claiming would realize right now at current pool depth. Multiply
        `value_tao` by an off-chain TAO/USD price for fiat value — the chain
        has no USD oracle.
        """

    async def root_basket_total_nav(self, *, block: Optional[int] = None) -> Balance:
        """Network-wide total basket NAV across all validators, in TAO.

        Sampling this over time yields the TAO/day flowing to root stakers.
        """

    async def root_baskets(self, *, block: Optional[int] = None) -> list[dict]:
        """Basket summaries for every validator with an active basket.

        The network-wide leaderboard: one `validator_basket_summary` record per
        validator with an active fund, sorted by NAV descending, each including
        its `basket_rate` (the cumulative entitlement accumulator: β raw units
        minted per rao of root stake, migration-seeded history included).
        Compare `lifetime_return` across validators to rank basket performance;
        for staker returns use `chain_pricing` (`staker_twr` / `stake_price`).
        """

    async def root_claim_threshold(self, *, block: Optional[int] = None) -> Balance:
        """The minimum TAO payout for a root dividend claim.

        `claim_root` and `claim_root_with_hotkey` silently skip any per-validator
        basket redemption whose estimated payout falls below this threshold; the
        entitlement keeps accruing and pays out once it clears. Set by root via
        `set_root_claim_threshold`.
        """

    async def stake(self, coldkey_ss58: str, hotkey_ss58: str, netuid: int, *, block: Optional[int] = None) -> Balance:
        """Alpha staked by a coldkey to a hotkey on a subnet (TAO when netuid is 0)."""

    async def stake_availability(self, coldkey_ss58: str, netuid: int, *, block: Optional[int] = None) -> dict:
        """Free vs locked stake for a coldkey on one subnet.

        `locked` is conviction-locked mass (plus any miner collateral reserved
        against the coldkey on that subnet). `available` is what can still be
        unstaked or transferred without moving lock mass. Both are denominated in
        the subnet's own currency (TAO on netuid 0).
        """

    async def stake_availability_for_coldkey(self, coldkey_ss58: str, netuids: list[int], *, block: Optional[int] = None) -> list[dict]:
        """Free vs locked stake for a coldkey across many subnets (one runtime call)."""

    async def stake_for_coldkey(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[StakePosition]:
        """Every stake position held by a coldkey, across all hotkeys and subnets.

        Each position's `stake` is denominated in the subnet's own currency: subnet
        alpha, or TAO when netuid is 0. Use `stake_value_for_coldkey` to mark alpha
        positions to TAO.
        """

    async def stake_for_coldkeys(self, coldkey_ss58s: list[str], *, block: Optional[int] = None) -> dict[str, list[StakePosition]]:
        """Every stake position for several coldkeys at once, in one runtime call.

        Each position's `stake` is denominated in the subnet's own currency: subnet
        alpha, or TAO when netuid is 0.
        """

    async def stake_value_for_coldkey(self, coldkey_ss58: str, *, block: Optional[int] = None) -> StakeValuation:
        """A coldkey's stake marked to TAO at spot prices (excludes slippage/fees), block-pinned."""

    async def stake_value_for_coldkeys(self, coldkey_ss58s: list[str], *, block: Optional[int] = None) -> dict[str, StakeValuation]:
        """Spot-price stake valuation for several coldkeys at once, at one block."""

    async def staking_hotkeys(self, coldkey_ss58: str, *, block: Optional[int] = None) -> list[str]:
        """Every hotkey associated with a coldkey's staking or root-basket state.

        Unlike `owned_hotkeys` this includes delegates the coldkey has nominated.
        A hotkey may remain listed with no current stake when a root-basket claim
        watermark still requires the relationship to be discoverable. During the
        v448 bounded cleanup, unrelated stale relationships may also remain until
        the cleanup cursor reaches them. Use `stake_for_coldkey` for the
        per-subnet amounts behind each entry.
        """

    async def total_alpha_staked(self, netuid: int, *, block: Optional[int] = None) -> Balance:
        """Total alpha currently staked on a subnet, across all hotkeys (TAO when netuid is 0).

        This is the chain-maintained O(1) aggregate: it equals the sum of
        `TotalHotkeyAlpha` for the subnet. Use this instead of walking every
        position. After the v448 upgrade, the historical total is backfilled over
        otherwise-idle blocks. Until the bounded migration finishes, keys ahead of
        its cursor are omitted; concurrent stake changes are reconciled by
        completion but are not necessarily visible in this aggregate immediately.
        """

    async def validator_basket(self, hotkey_ss58: str, *, block: Optional[int] = None) -> list[dict]:
        """A validator's basket holdings: per subnet, the alpha held and its TAO value.

        The netuid-0 entry is the basket's TAO cash slot (held as root stake, so
        alpha and value coincide). Values are realizable quotes — what selling
        the holding would actually fetch at current pool depth — not spot marks.
        """

    async def validator_basket_nav(self, hotkey_ss58: str, *, block: Optional[int] = None) -> Balance:
        """A validator's basket net asset value in TAO (realizable quote)."""

    async def validator_basket_summary(self, hotkey_ss58: str, *, block: Optional[int] = None) -> dict:
        """Everything about one validator's basket, in a single call.

        Valuation (realizable NAV and spot NAV), lifetime deposited/redeemed TAO
        and the lifetime return multiple `(nav + redeemed) / deposited`, the
        validator's root weight vector, the per-subnet alpha holdings each
        valued at spot and at realizable depth, and `basket_rate` — the
        cumulative β raw units minted per rao of root stake (a lifetime
        accumulator that includes migration-seeded history). For staker returns
        use `chain_pricing` (`staker_twr` / `stake_price` ratios), not rate
        deltas. All figures are TAO (or alpha for the holdings themselves).
        """

class Subnets(_ReadNamespace):
    """Aggregating/decoding subnet reads, plus every "Subnets" read."""

    async def state(self, netuid: int, block: Optional[int] = None) -> Optional[SubnetLifecycleState]:
        """Reporting lifecycle for one subnet, including deferred dissolution."""

    async def states(self, block: Optional[int] = None) -> dict[int, SubnetLifecycleState]:
        """Reporting lifecycle for every active or dissolving subnet."""

    async def burn(self, netuid: int, block: Optional[int] = None) -> Balance:
        """Current burn (recycle) cost to register on a subnet."""

    async def commit_reveal_enabled(self, netuid: int, block: Optional[int] = None) -> bool:
        """Whether commit-reveal weights are enabled on a subnet."""

    async def metagraph(self, netuid: int, block: Optional[int] = None, *, commitments: bool = True, revealed_encoding: CommitmentEncoding = 'raw') -> Optional[Metagraph]:
        """The typed metagraph for a subnet, or None when it does not exist.

        Every neuron with stakes, scores, axon endpoint, identity, and (unless
        ``commitments=False``) its on-chain commitment with timelock/decryption
        status. See :class:`Metagraph`. (This shadows the registry's raw
        ``metagraph`` read, which stays reachable via ``client.read("metagraph")``.)
        Set ``revealed_encoding="scale"`` only for known legacy SCALE payloads;
        the default preserves raw revealed plaintext.
        """

    async def commitments(self, netuid: int, block: Optional[int] = None, *, revealed_encoding: CommitmentEncoding = 'raw') -> dict[str, NeuronCommitment]:
        """Every commitment on a subnet, keyed by hotkey, newest first.

        The bulk view a subnet owner polls: each entry carries the hotkey, its
        uid (None once deregistered), the visible content (``.value``), the
        commit block, how long it has been on chain (``.duration`` /
        ``.age_blocks``), and its reveal state (``.is_revealed`` / ``.status``
        / ``.reveals_at``), plus the chain-decrypted history (``.revealed``).
        Much cheaper than ``metagraph()`` when commitments are all you need.
        Set ``revealed_encoding="scale"`` only for known legacy SCALE payloads;
        the default preserves raw revealed plaintext.
        """

    async def info(self, netuid: int, block: Optional[int] = None) -> SubnetInfo:
        """Tempo, burn, and neuron count for one subnet (the three reads run concurrently)."""

    async def all(self, block: Optional[int] = None) -> list[SubnetInfo]:
        """Info for every subnet, fetched in four batched map queries rather than
        one-query-per-subnet. This is what listing should use.
        """

    async def mechanism_count(self, netuid: int, *, block: Optional[int] = None) -> int:
        """Current mechanism count configured for a subnet."""

    async def mechanism_emission_split(self, netuid: int, *, block: Optional[int] = None) -> list[int]:
        """Emission split between mechanisms on a subnet.

        Returns the raw on-chain per-mechanism share values, in mechanism order; an
        empty list means no explicit split is set.
        """

    async def services(self, netuid: int, *, block: Optional[int] = None) -> dict[str, dict]:
        """Every service published on a subnet, by hotkey.

        Each `url` points to its hotkey's own document of its services and the
        payments they accept; the chain does not check what it says. Gamma is
        spent at a service's hotkey with `spend_gamma`. `owner` marks the subnet
        owner's hotkey while the owner owns it. A url that is not printable text
        is returned as 0x-hex.
        """

    async def subnet(self, netuid: int, *, block: Optional[int] = None) -> SubnetInfo:
        """Tempo, burn, and neuron count for one subnet (the three reads run concurrently)."""

    async def subnet_emission_weights(self, netuid: int, *, block: Optional[int] = None) -> Optional[SubnetEmissionWeights]:
        """The subnet's emission weight vector `[burn, recycle, owner, validator,
        miner]` with the bounds that apply to it, or None if the subnet does not
        exist (the root subnet has no vector).

        Pair with the `set_subnet_emission_weights` intent: `min_validator`
        and `created_via_lease` are the per-subnet inputs the chain uses to
        accept or reject a change (`min_validator` moves with root stake, alpha
        issuance and the global TAO weight, so it is a snapshot of this block).
        """

    async def subnet_hyperparameters(self, netuid: int, *, block: Optional[int] = None) -> Optional[dict]:
        """All hyperparameters for a subnet, as a flat name -> raw value mapping.

        The set of names is version-dependent; None if the subnet does not exist.
        Uses the forward-compatible `get_subnet_hyperparams_v3` runtime API, so
        newly added chain hyperparameters (e.g. `burn_half_life`) show up
        without a client update.
        """

    async def subnet_identity(self, netuid: int, *, block: Optional[int] = None) -> Optional[dict]:
        """The identity metadata of a subnet, or None."""

    async def subnet_names(self, *, block: Optional[int] = None) -> dict[int, str]:
        """Registered name of every subnet that published an identity, keyed by netuid."""

    async def subnet_registration_cost(self, *, block: Optional[int] = None) -> Balance:
        """Current cost to register a new subnet.

        Denominated in TAO. The cost is dynamic: it rises when subnets register
        and decays back down over time.
        """

    async def subnet_start_schedule(self, netuid: int, *, block: Optional[int] = None) -> dict:
        """When a registered subnet can call `start_call`.

        All values are block numbers: the subnet can start once the current block
        reaches `earliest_start_block` (registration block plus the chain's delay).
        """

    async def subnet_state(self, netuid: int, *, block: Optional[int] = None) -> Optional[SubnetLifecycleState]:
        """Reporting lifecycle for one subnet, or None after cleanup/nonexistence."""

    async def subnet_states(self, *, block: Optional[int] = None) -> dict[int, SubnetLifecycleState]:
        """Reporting lifecycle for every active or dissolving subnet."""

    async def subnet_tao_flows(self, *, block: Optional[int] = None) -> dict[int, float]:
        """Per-subnet EMA of net TAO flow, in rao per block.

        TAO flow is the chain's running measure of user stake activity on a
        subnet: every stake adds to the accumulator and every unstake subtracts,
        so a positive value means TAO is (on average) flowing into the subnet
        and a negative value means it is flowing out. The chain smooths the
        per-block accumulator (`SubnetTaoFlow`) into an exponential moving
        average (`SubnetEmaTaoFlow`); this read returns that EMA per netuid.
        Subnets with no recorded flow are omitted.
        """

    async def subnets(self, *, block: Optional[int] = None) -> list[SubnetInfo]:
        """Info for every subnet, fetched in four batched map queries rather than
        one-query-per-subnet. This is what listing should use.
        """

    async def token_symbols(self, *, block: Optional[int] = None) -> dict[int, str]:
        """Chain-registered token symbol of every subnet, keyed by netuid.

        Connecting runs this automatically (through a disk cache) and
        installs the result as the connection's display symbols, so balances
        decoded by that client render with each subnet's real symbol.
        """

class Weights(_ReadNamespace):
    """Weights, bonds, and timelocked weight commits."""

    async def bonds(self, netuid: int, mechid: int = 0, *, block: Optional[int] = None) -> dict[int, dict[int, float]]:
        """Validator bond rows as `{validator_uid: {miner_uid: bond}}`, scaled to 0..1.

        Bonds are the slow EMA of a validator's stake-weighted weights that pays
        its dividends; unlike weights their magnitude is meaningful, so values are
        scaled by the u16 maximum (1.0 = the largest bond the chain can store)
        rather than row-normalized.
        """

    async def mech_weight_delegate(self, netuid: int, mechid: int = 0, hotkey_ss58: Optional[str] = None, *, block: Optional[int] = None) -> Optional[str]:
        """The account authorized to set weights for this hotkey/mechanism, or None."""

    async def timelocked_weight_commits(self, netuid: int, mechid: int = 0, *, block: Optional[int] = None) -> dict[int, list[dict]]:
        """Pending (still-encrypted) commit-reveal weight commits, grouped by epoch.

        Each entry carries the committing `hotkey`, the `commit_block`, the drand
        `reveal_round` at which the chain auto-decrypts and applies it, `reveals_at`
        (that round's UTC time, computed locally), and the `ciphertext`. Entries
        disappear from this map once revealed — revealed weights show up in the
        `weights` read.
        """

    async def weights(self, netuid: int, mechid: int = 0, *, block: Optional[int] = None) -> dict[int, dict[int, float]]:
        """Validator weight rows as `{validator_uid: {miner_uid: fraction}}`, each row summing to 1.

        The chain stores max-upscaled u16 values whose absolute scale carries no
        meaning — consensus only uses within-row proportions — so rows are
        normalized to fractions here. On commit-reveal subnets a validator's row
        updates only when its timelocked commit reveals (see
        `timelocked_weight_commits` for what is pending).
        """

NAMESPACES: dict[str, type[_ReadNamespace]]

async def _scoped(view: Any, block: Optional[int]) -> Any: ...
def _accepts_pin(spec: Any) -> bool: ...
