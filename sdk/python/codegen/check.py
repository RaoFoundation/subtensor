"""CI checks for the generated layer.

- ``--drift <endpoint>``: regenerate from a live node and fail if the committed
  output differs (the "generated code must match the chain" gate).
- ``--names``: assert the error classification and the generated catalog agree
  in both directions — every name the SDK classifies still exists on chain (a
  rename is caught rather than silently degrading to UNKNOWN), and every name
  on chain classifies to a semantic code (a new runtime error must be
  deliberately mapped before it can ship).
- ``--units``: assert the hyperparameter hand table agrees with the unit each
  parameter's storage value type identity dictates. Pre-newtype metadata
  carries no unit-bearing identities, so the gate passes trivially there; it
  bites after a regen against a runtime with PerU16/TaoBalance newtypes.
- ``--namespaces``: assert the committed ``bittensor/namespaces.pyi`` stub
  matches what the read registry generates — a read added without regenerating
  the stub (or a category with no namespace class) fails here.

Exit code 0 = ok, 1 = mismatch.
"""

from __future__ import annotations

import sys
from pathlib import Path

from .emit_python import artifacts
from .metadata import dump

OUT_DIR = Path(__file__).resolve().parent.parent / "bittensor" / "_generated"


def check_drift(endpoint: str) -> int:
    ir = dump(endpoint)
    expected = artifacts(ir)
    mismatches = []
    for filename, content in expected.items():
        path = OUT_DIR / filename
        if not path.exists() or path.read_text() != content:
            mismatches.append(filename)
    orphans = sorted(
        p.name
        for p in OUT_DIR.iterdir()
        if p.is_file() and p.name not in expected and not p.name.startswith(".")
    )
    if mismatches:
        print(f"DRIFT: committed generated files differ from chain metadata: {mismatches}")
        print("Run: python -m codegen <endpoint>")
    if orphans:
        print(f"DRIFT: files in {OUT_DIR} not produced by codegen (delete them): {orphans}")
    if mismatches or orphans:
        return 1
    print("no drift: generated layer matches chain metadata")
    return 0


# Pallets whose calls must each have a deliberate status: wrapped by an intent,
# or listed here as raw-only (usable via substrate.compose, but no semantic wrapper).
COVERED_PALLETS = (
    "SubtensorModule",
    "Balances",
    "Proxy",
    "Utility",
    "Multisig",
    "Crowdloan",
    "Swap",
    "LimitOrders",
    "MevShield",
    "EVM",
    "Commitments",
    "AdminUtils",
    "Contracts",
    "HashedAccounts",
    "Tusd",
    "LiquidityBook",
    "Rails",
    "Lending",
)

RAW_ONLY: dict[str, set[str]] = {
    # The rails' admin and guardian calls: root sets bridges, caps and markets, and
    # the bridge validators' nodes attest what they see.
    "Tusd": {"set_bridge", "set_bridge_enabled"},
    "LiquidityBook": {
        "set_enabled",
        "set_fee_parameters",
        "set_swap_caps",
        "remove_protocol_liquidity",
    },
    "Rails": {
        # The bridge validators' nodes attest orders, signatures and deliveries.
        "attest",
        # The same with a post-quantum proof; root sets the keys and the policy.
        "attest_with_proof",
        "set_pq_key",
        "set_attestation_policy",
        # Root registers the bridge validators, starts a bridge and sets its terms.
        "add_bridge_authority",
        "remove_bridge_authority",
        "replace_bridge_authority",
        "retire_epochs",
        "set_bridge_threshold",
        "set_bridge_mailbox",
        "set_chain_confirmations",
        "start",
        "set_alpha_token_code",
        "set_market_rules",
        "set_market_blocked",
        "set_totals_policy",
        "set_beta_allowlist",
        "set_beta_payers",
        "set_tao_harvest_period",
        "adopt_tao_reserve",
        # A keeper claims what the TAO vault's stake earned.
        "harvest_tao",
        "set_guardian",
        "set_paused",
        "register_token",
        "set_tao_cap",
        "open_market",
        "list_market",
        "set_market_cap",
        # Root sets the tUSD fee of a chain and pays out of the treasury.
        "set_tusd_fee",
        "pay_treasury",
        "skip_order",
        "set_max_order_slots",
        # A keeper has the hub send a portal its order limit.
        "grant_slots",
        # Root sets the limits of a chain and the rate of one subnet on it. A keeper has
        # the hub send a portal the limits again.
        "set_bridge_limits",
        "set_bridge_netuid_limit",
        "send_bridge_limits",
        # Reserved for lock-and-mint: the call keeps its index and always fails.
        "bridge_lock_gamma",
        # The hub opens the basket of each root validator. Root sets their terms, keeps
        # validators out and lists a basket by hand. A keeper claims what its stake
        # earned and rebalances it.
        "set_basket_cap",
        "set_basket_rules",
        "set_basket_blocked",
        "set_basket_token_code",
        "list_basket",
        "rebalance_basket",
        "harvest_basket",
    },
    # Ordinary funding and migration intents insert registration automatically
    # when they have the recipient descriptor. Expose standalone sponsorship
    # through the raw call surface, not a second wallet-creation workflow.
    "HashedAccounts": {
        "register",
        "check_registered",
        "check_registration_deposit",
        # Composite protection is composed by MultisigGroup and derivative
        # helpers, with the exact call approved by its actual authority.
        "register_derived",
        "register_derived_sponsored",
        "check_derived",
    },
    "SubtensorModule": {
        # Both the mapped H160 wallet and its hotkey approve this call via Multisig.
        "associate_pq_evm_key",
        # Bounded, per-subnet rate-limited owner remark for ownership challenges.
        "subnet_owner_remark",
        # sudo/admin/root-origin operations — deliberately not agent-executable
        "sudo_set_max_childkey_take",
        "sudo_set_min_childkey_take",
        "sudo_set_tx_childkey_take_rate_limit",
        "sudo_set_voting_power_ema_alpha",
        "trigger_epoch",
        "dissolve_network",
        "root_dissolve_network",
        # legacy / superseded weight paths (mechanism variants are wrapped;
        # reveal_weights is wrapped by the RevealWeights intent for salt commits)
        "set_weights",
        "commit_weights",
        "commit_crv3_mechanism_weights",
        "commit_timelocked_weights",
        "batch_set_weights",
        "batch_commit_weights",
        "batch_reveal_weights",
        # Legacy uncapped registrations; BurnedRegister sends register_limit.
        "register",
        "burned_register",
        # coldkey swap: swap/execute/clear/dispute/release are wrapped by
        # intents; these remain raw — the closed announce calls, deprecated
        # schedule, or root-only reset
        "announce_coldkey_swap",
        "announce_coldkey_swap_v2",
        "reset_coldkey_swap",
        "reset_coldkey_swap_keep_locked",
        "schedule_swap_coldkey",
        "swap_hotkey_v2",
        # locks / liquidity-adjacent (lock_stake, move_lock, set_perpetual_lock,
        # set_reject_locked_alpha are wrapped by lock intents)
        # alpha burn/recycle + buyback variants (add_stake_burn is wrapped)
        "burn_alpha",
        "add_stake_and_lock",
        "recycle_alpha",
        "remove_stake_full_limit",
        # identity / metadata / misc (set_identity / set_subnet_identity /
        # update_symbol are wrapped)
        "register_network_with_identity",
        "set_auto_parent_delegation_enabled",
        "set_pending_childkey_cooldown",
        "enable_voting_power_tracking",
        "disable_voting_power_tracking",
        # Deprecated no-op compatibility stubs (call indices 139/140). Functional
        # updates go through AdminUtils.sudo_set_tempo / sudo_set_activity_cutoff_factor.
        "set_tempo",
        "set_activity_cutoff_factor",
        # TAO/USD price feed — signed by the oracle only, not agent-executable
        "feed_tao_usd_price",
    },
    "Balances": {
        # force_* are root-origin; burn/upgrade are niche
        "burn",
        "force_adjust_total_issuance",
        "force_set_balance",
        "force_transfer",
        "force_unreserve",
        "upgrade_accounts",
    },
    "Utility": {
        # non-atomic variants — the Batch intent wraps batch_all (atomic) only;
        # partial application is a footgun for agents
        "batch",
        "force_batch",
        # origin/dispatch plumbing — niche
        "as_derivative",
        "as_protected_derivative",
        "as_safe_derivative",
        "dispatch_as",
        "dispatch_as_fallible",
        "if_else",
        "with_weight",
    },
    "Multisig": {
        # deposit maintenance — niche; the four multisig operations are wrapped
        "poke_deposit",
        "poke_deposit_safe",
    },
    "Swap": {
        # all user LP calls are DEPRECATED on-chain (per runtime metadata docs);
        # the rest are subnet-owner/admin. Reachable via the raw-call escape hatch.
        "add_liquidity",
        "modify_position",
        "remove_liquidity",
        "disable_lp",
        "clear_fee_rate",
        "set_default_fee_rate",
        "set_fee_rate",
        "toggle_user_liquidity",
    },
    "LimitOrders": {
        # Order execution and owner-authorized operations have intents.
        # Administrative maintenance remains available as raw calls.
        "set_pallet_status",
        "prune_linked_output",
    },
    "MevShield": {
        # submit_encrypted is exposed via client.submit_shielded (a submission mode,
        # not a declarative intent — it encrypts a signed inner extrinsic). The rest
        # are the per-block inherent (announce_next_key), admin config setters, and
        # the low-level store_encrypted.
        "submit_encrypted",
        "store_encrypted",
        "announce_next_key",
        "set_max_extrinsic_weight",
        "set_max_pending_extrinsics_number",
        "set_on_initialize_weight",
        "set_stored_extrinsic_lifetime",
    },
    "EVM": {
        # raw EVM execution from a substrate origin — Ethereum tooling (or the
        # `btcli evm` group's JSON-RPC path) is the right way to run EVM code;
        # withdraw is wrapped by the EvmWithdraw intent
        "call",
        "create",
        "create2",
        # deployment whitelist admin (root/sudo; localnet setup uses these via
        # the raw-call escape hatch)
        "disable_whitelist",
        "set_whitelist",
    },
    "Proxy": {
        # the dispatch wrapper itself — used by the executor's proxy signing
        # mode (proxy_for=...), not expressed as a standalone intent
        "proxy",
        # announced-proxy flow (non-zero delay): announce / reject / remove /
        # proxy_announced are wrapped by intents (protected-account UX)
        # pure (keyless) proxies are wrapped (create_pure/kill_pure); deposit
        # maintenance stays raw — niche
        "poke_deposit",
        "set_real_pays_fee",
    },
    "Commitments": {
        # hotkey-origin commitment payload; no semantic intent yet (raw-call /
        # governance e2e). Fee routes to the owning coldkey when non-zero.
        "set_commitment",
        # root/sudo storage limit
        "set_max_space",
    },
    "AdminUtils": {
        # root/sudo-origin chain administration — deliberately not agent-executable.
        # Enumerated explicitly (not computed) so a newly added unwrapped call is
        # flagged as missing and requires a deliberate wrap-or-raw-only decision.
        "schedule_grandpa_change",
        "schedule_legacy_grandpa_change",
        "register_pq_authority",
        "activate_pq_consensus",
        "cancel_pq_consensus_activation",
        "force_activate_pq_consensus",
        "clear_pq_authority_registrations",
        "remove_pq_authority",
        # legacy absolute-blocks cutoff — superseded by the owner-settable
        # `sudo_set_activity_cutoff_factor` (per-mille of tempo), which the
        # SetHyperparameter intent wraps as `activity_cutoff_factor`
        "sudo_set_activity_cutoff",
        "sudo_set_adjustment_interval",
        "sudo_set_admin_freeze_window",
        "sudo_set_ck_burn",
        "sudo_set_coldkey_swap_announcement_delay",
        "sudo_set_coldkey_swap_cost",
        "sudo_set_coldkey_swap_reannouncement_delay",
        "sudo_set_commit_reveal_version",
        "sudo_set_default_take",
        "sudo_set_default_swap_fee_rate",
        "sudo_set_difficulty",
        "sudo_set_dissolve_network_schedule_duration",
        "sudo_set_ema_price_halving_period",
        # emission gate tuning (v440/v441) — root-only, no semantic wrapper
        "sudo_set_emission_bar_quantile",
        "sudo_set_emission_bar_rank",
        "sudo_enable_flow_gate",
        "sudo_set_flow_maturity_rate",
        "sudo_set_flow_cover_cap_bps",
        "sudo_set_flow_short_min_hold",
        "sudo_set_flow_pending_cover_bps",
        "sudo_set_flow_burn_bonus_bps",
        "sudo_set_flow_gate_temperature",
        "sudo_set_flow_price_maturity_lambda",
        "sudo_set_flow_price_liquidity_k",
        "sudo_set_max_subnet_emission_share",
        "sudo_set_price_gate_enabled",
        "sudo_set_flow_lock_bonus_bps",
        "sudo_set_flow_decay_rate",
        "sudo_set_emission_gate_exponent",
        "sudo_set_evm_chain_id",
        "sudo_set_gamma_enabled",
        "sudo_set_hotkey_swap_cost",
        "sudo_set_kappa",
        "sudo_set_length_fee",
        "sudo_set_liquid_alpha_consensus_mode",
        "sudo_set_lock_reduction_interval",
        "sudo_set_max_allowed_validators",
        "sudo_set_max_epochs_per_block",
        "sudo_set_max_mechanism_count",
        # unused uneven-split setter — removed from the intent/CLI surface;
        # still reachable via `btcli call` if needed
        "sudo_set_mechanism_emission_split",
        "sudo_set_max_registrations_per_block",
        # root-only Yuma timelocked commit queue cap
        "sudo_set_max_timelocked_commits_per_hotkey",
        "sudo_set_min_allowed_uids",
        "sudo_set_min_delegate_take",
        "sudo_set_min_difficulty",
        "sudo_set_min_non_immune_uids",
        "sudo_set_minimum_fee_multiplier",
        "sudo_set_net_tao_flow_enabled",
        "sudo_set_network_immunity_period",
        "sudo_set_network_min_lock_cost",
        "sudo_set_network_rate_limit",
        "sudo_set_nominator_min_required_stake",
        "sudo_set_owner_hparam_rate_limit",
        "sudo_set_rao_recycled",
        "sudo_set_recycle_or_burn",
        # global burn-vs-recycle switch for TAO removals — root-only
        "sudo_set_tao_removal_mode",
        # basket concentration cap (swap_basket guardrail) — root-only, no semantic wrapper
        "sudo_set_basket_concentration_cap",
        # validator basket trading gates and budget — root-only governance toggles
        "sudo_set_basket_trading_enabled",
        "sudo_set_hashed_accounts_enabled",
        "sudo_set_hashed_account_registration_deposit",
        "sudo_set_basket_trading_frozen",
        "sudo_set_basket_daily_turnover_cap",
        "sudo_set_basket_liquidity_cap",
        "sudo_set_basket_min_trade_tao",
        "sudo_set_basket_trade_max_slippage_bps",
        "sudo_set_basket_trade_price_reference",
        "sudo_set_basket_trade_refill_blocks",
        "sudo_set_basket_claim_dust",
        "sudo_set_sn_owner_hotkey",
        "sudo_set_stake_threshold",
        # measured alpha-staker yield EMA half-life for lending shorts — root-only
        "sudo_set_staker_yield_half_life_blocks",
        "sudo_set_start_call_delay",
        # annual matched SubnetTAO/SubnetAlphaIn burn — root-only
        "sudo_set_pool_liquidity_tax_bps",
        # superseded by v2, which the SetSubnetEmissionWeights intent sends
        "sudo_set_subnet_emission_weights",
        # global owner-update interval for the emission weight vector — root-only
        "sudo_set_subnet_emission_weights_rate_limit",
        "sudo_set_subnet_limit",
        "sudo_set_subnet_moving_alpha",
        # owner-cut setters deprecated by the emission weight vector (both always
        # fail with Error::Deprecated; use SetSubnetEmissionWeights)
        "sudo_set_subnet_owner_cut",
        "sudo_set_owner_cut_enabled",
        "sudo_set_subtoken_enabled",
        "sudo_set_tao_flow_cutoff",
        "sudo_set_tao_flow_normalization_exponent",
        "sudo_set_tao_flow_smoothing_factor",
        "sudo_set_tao_usd_price_oracle",
        "sudo_set_target_registrations_per_interval",
        "sudo_set_total_issuance",
        "sudo_set_tx_delegate_take_rate_limit",
        "sudo_set_tx_rate_limit",
        "sudo_set_weights_set_rate_limit",
        "sudo_set_weight_fee",
        "sudo_toggle_evm_precompile",
        "swap_authorities",
        "swap_legacy_authorities",
    },
    "Lending": {
        # root-only position-limit administration remains a raw call.
        "set_max_positions_per_holder",
        # opt-in bounded free-TAO top-up close for insolvent/locked buy-longs.
        "close_buy_long_v2",
    },
    "Contracts": {
        # ink/WASM contract execution — use Ethereum tooling or the raw-call
        # escape hatch; deprecated *_old_weight variants stay for on-chain Call
        # migration only
        "call",
        "call_old_weight",
        "instantiate",
        "instantiate_old_weight",
        "instantiate_with_code",
        "instantiate_with_code_old_weight",
        "migrate",
        "remove_code",
        "set_code",
        "upload_code",
    },
}


def check_coverage() -> int:
    from bittensor._generated import calls as generated_calls
    from bittensor.intents import REGISTRY
    from bittensor.reads import REGISTRY as READS

    wrapped = {pair for cls in REGISTRY.values() for pair in cls.wraps}
    problems: list[str] = []
    for pallet in COVERED_PALLETS:
        cls = getattr(generated_calls, pallet)
        chain_calls = {n for n, v in vars(cls).items() if isinstance(v, staticmethod)}
        raw_only = RAW_ONLY.get(pallet, set())

        missing = sorted(n for n in chain_calls if (pallet, n) not in wrapped and n not in raw_only)
        stale = sorted(n for n in raw_only if n not in chain_calls)
        both = sorted(n for n in raw_only if (pallet, n) in wrapped)
        if missing:
            problems.append(f"{pallet}: calls with no status (wrap or list raw-only): {missing}")
        if stale:
            problems.append(f"{pallet}: raw-only entries no longer on chain: {stale}")
        if both:
            problems.append(f"{pallet}: listed raw-only but also wrapped: {both}")

    # Verify integrity: a declared verify must name a registered read, and a
    # root-origin write with no paired verify read is a docs bug.
    for op, intent_cls in sorted(REGISTRY.items()):
        if intent_cls.verify is not None and intent_cls.verify not in READS:
            problems.append(
                f"{op}: verify names {intent_cls.verify!r}, which is not a registered read"
            )
        if intent_cls.origin == "root" and intent_cls.verify is None:
            problems.append(f"{op}: origin is 'root' but no verify read is declared")

    if problems:
        for p in problems:
            print(f"COVERAGE: {p}")
        return 1
    total = sum(
        len(
            {n for n, v in vars(getattr(generated_calls, p)).items() if isinstance(v, staticmethod)}
        )
        for p in COVERED_PALLETS
    )
    print(f"coverage ok: all {total} calls in {COVERED_PALLETS} are wrapped or explicitly raw-only")
    return 0


# u8 codes from common/src/transaction_error.rs (CustomTransactionError: 0..=27, 255)
# and runtime/src/evm_origin.rs (InvalidTransaction::Custom(220 | 221)).
# Keep in lockstep when Rust adds/removes variants.
_RUST_CUSTOM_TRANSACTION_CODES = frozenset(range(28)) | {220, 221, 255}


def check_names() -> int:
    from bittensor._generated.errors import ERRORS
    from bittensor.error_descriptions import DESCRIPTIONS
    from bittensor.error_map import (
        CUSTOM_TRANSACTION_ERRORS,
        DISPATCH_ERRORS,
        INVALID_TRANSACTION_ERRORS,
        NAME_TO_CODE,
        ErrorCode,
    )
    from bittensor.result import EXPLANATIONS, REMEDIATION, classify_error

    catalog = {info.name for info in ERRORS.values()}
    stale = sorted(name for name in NAME_TO_CODE if name not in catalog)
    unclassified = sorted(name for name in catalog if classify_error("", name) is ErrorCode.UNKNOWN)
    undescribed = sorted(name for name in NAME_TO_CODE if name not in DESCRIPTIONS)
    orphan_descriptions = sorted(name for name in DESCRIPTIONS if name not in NAME_TO_CODE)
    empty = sorted(name for name, text in DESCRIPTIONS.items() if not text.strip())

    custom_codes = set(CUSTOM_TRANSACTION_ERRORS)
    missing_custom = sorted(_RUST_CUSTOM_TRANSACTION_CODES - custom_codes)
    extra_custom = sorted(custom_codes - _RUST_CUSTOM_TRANSACTION_CODES)
    custom_unclassified = sorted(
        name
        for name in CUSTOM_TRANSACTION_ERRORS.values()
        if name not in NAME_TO_CODE and name not in DISPATCH_ERRORS
    )
    invalid_unclassified = sorted(
        name
        for _, name in INVALID_TRANSACTION_ERRORS
        if name not in NAME_TO_CODE and name not in DISPATCH_ERRORS
    )
    empty_dispatch = sorted(
        name for name, (_code, prose) in DISPATCH_ERRORS.items() if not (prose or "").strip()
    )
    missing_explanations = sorted(code for code in ErrorCode if code not in EXPLANATIONS)
    missing_remediation = sorted(code for code in ErrorCode if code not in REMEDIATION)

    failed = False
    if stale:
        print(f"STALE: error names classified by the SDK but absent from chain: {stale}")
        failed = True
    if unclassified:
        print(
            "UNCLASSIFIED: chain error names with no semantic code "
            f"(add them to bittensor/error_map.py): {unclassified}"
        )
        failed = True
    if undescribed:
        print(
            "UNDESCRIBED: classified error names with no description "
            f"(add them under bittensor/error_descriptions/<pallet>.py): {undescribed}"
        )
        failed = True
    if orphan_descriptions:
        print(
            "ORPHANED: described error names no longer classified "
            f"(remove them from bittensor/error_descriptions/<pallet>.py): {orphan_descriptions}"
        )
        failed = True
    if empty:
        print(
            "EMPTY: described error names with blank prose "
            f"(fill them in bittensor/error_descriptions/<pallet>.py): {empty}"
        )
        failed = True
    if missing_custom or extra_custom:
        print(
            "CUSTOM_CODES: SDK CUSTOM_TRANSACTION_ERRORS drifted from "
            f"common/src/transaction_error.rs — missing={missing_custom} extra={extra_custom}"
        )
        failed = True
    if custom_unclassified:
        print(
            "CUSTOM_UNCLASSIFIED: custom-transaction names not in NAME_TO_CODE or "
            f"DISPATCH_ERRORS: {custom_unclassified}"
        )
        failed = True
    if invalid_unclassified:
        print(
            "INVALID_UNCLASSIFIED: InvalidTransaction names not in NAME_TO_CODE or "
            f"DISPATCH_ERRORS: {invalid_unclassified}"
        )
        failed = True
    if empty_dispatch:
        print(f"EMPTY_DISPATCH: DISPATCH_ERRORS entries with blank prose: {empty_dispatch}")
        failed = True
    if missing_explanations:
        print(f"MISSING_EXPLANATIONS: ErrorCodes without EXPLANATIONS: {missing_explanations}")
        failed = True
    if missing_remediation:
        print(f"MISSING_REMEDIATION: ErrorCodes without REMEDIATION: {missing_remediation}")
        failed = True
    if failed:
        return 1
    print(
        f"names ok: all {len(catalog)} chain error names classify to a semantic code, "
        "every classified name is described (non-empty), no mapped name is stale, "
        f"{len(CUSTOM_TRANSACTION_ERRORS)} custom codes sync with Rust, "
        f"{len(DISPATCH_ERRORS)} dispatch errors and all ErrorCodes have prose/remediation"
    )
    return 0


def check_namespaces() -> int:
    from .emit_namespaces import OUT_PATH, generate

    expected = generate()
    if not OUT_PATH.exists() or OUT_PATH.read_text() != expected:
        print("DRIFT: bittensor/namespaces.pyi is stale vs the read registry")
        print("Run: uv run python -m codegen.emit_namespaces")
        return 1
    from bittensor.reads import REGISTRY

    print(f"namespaces ok: namespaces.pyi covers all {len(REGISTRY)} registered reads")
    return 0


def check_units() -> int:
    from bittensor import hyperparams

    problems: list[str] = []
    derived = 0
    for name, meta in hyperparams.HYPERPARAMS.items():
        if not meta.short:
            problems.append(f"{name}: no short description (the listing's blurb column)")
        elif len(meta.short) > hyperparams.SHORT_MAX:
            problems.append(
                f"{name}: short description is {len(meta.short)} chars "
                f"(max {hyperparams.SHORT_MAX}): {meta.short!r}"
            )
        metadata_kind = hyperparams.metadata_kind(name)
        if metadata_kind is None:
            # No dedicated storage value, or the (pre-newtype) metadata
            # carries no unit-bearing identity — the hand table stands alone.
            continue
        derived += 1
        if metadata_kind != meta.kind:
            item = hyperparams.STORAGE_ITEMS[name]
            ident = getattr(item, "value_type_ident", "")
            problems.append(
                f"{name}: hand table says {meta.kind!r} but storage "
                f"{item.container}.{item.name} is {ident!r} (kind {metadata_kind!r})"
            )
    if problems:
        for p in problems:
            print(f"UNITS: {p}")
        return 1
    print(
        f"units ok: {derived} metadata-derived hyperparameter kinds agree with the hand "
        f"table ({len(hyperparams.HYPERPARAMS) - derived} carry no unit-bearing identity), "
        f"and all {len(hyperparams.HYPERPARAMS)} carry a short description"
    )
    return 0


def main() -> None:
    args = sys.argv[1:]
    if not args:
        print(
            "usage: python -m codegen.check "
            "--names | --coverage | --units | --namespaces | --drift <endpoint>"
        )
        raise SystemExit(2)
    if args[0] == "--names":
        raise SystemExit(check_names())
    if args[0] == "--coverage":
        raise SystemExit(check_coverage())
    if args[0] == "--units":
        raise SystemExit(check_units())
    if args[0] == "--namespaces":
        raise SystemExit(check_namespaces())
    if args[0] == "--drift":
        endpoint = args[1] if len(args) > 1 else "ws://127.0.0.1:9944"
        raise SystemExit(check_drift(endpoint))
    print(f"unknown option: {args[0]}")
    raise SystemExit(2)


if __name__ == "__main__":
    main()
