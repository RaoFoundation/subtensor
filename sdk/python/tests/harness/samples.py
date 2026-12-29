"""Sample arguments for every registered intent and read.

The single source of truth for the offline registry table tests against
FakeSubstrate. A meta-test asserts every entry in
``bittensor.intents.REGISTRY`` / ``bittensor.reads.REGISTRY`` has a sample
here, so adding an operation without wiring it into the test tables fails CI.

Addresses are the standard dev keys, derived (not hardcoded) so they stay
correct if the ss58 format ever changes.
"""

from __future__ import annotations

from types import SimpleNamespace

from bittensor.keyfiles import Keypair

ALICE = Keypair.create_from_uri("//Alice").ss58_address
ALICE_HOT = Keypair.create_from_uri("//Alice//hot").ss58_address
BOB = Keypair.create_from_uri("//Bob").ss58_address
BOB_HOT = Keypair.create_from_uri("//Bob//hot").ss58_address

_U64_MAX = 2**64 - 1
_OWNER_18 = (11796 * _U64_MAX) // 65535
_VALIDATOR_41 = (_U64_MAX - _OWNER_18) // 2
# Mainnet ``SubtensorInitialTaoWeight`` (~5.27%).
TAO_WEIGHT = 971_718_665_099_567_868
# Root TAO and the sample subnet's alpha issuance (rao) the emission fixtures
# are seeded with; root's baseline share ``V0 * x / (x + A)`` is derived from
# them exactly as the chain's ``get_subnet_emission_weights`` reports it.
EMISSION_ROOT_TAO = 5_443_000 * 10**9
EMISSION_ALPHA_ISSUANCE = 6_457_000 * 10**9
_ROOT_X = EMISSION_ROOT_TAO * TAO_WEIGHT // _U64_MAX
ROOT_BASELINE_SHARE = _VALIDATOR_41 * _ROOT_X // (_ROOT_X + EMISSION_ALPHA_ISSUANCE)

# The chain's default emission weight vector as ``get_subnet_emission_weights``
# decodes it (mainnet: 18% owner, 41% validator, 41% miner); root is paid its
# baseline share off the top of the validator slot, so on the default vector
# ``root_share == root_baseline_share``.
EMISSION_WEIGHTS_INFO: dict = {
    "netuid": 1,
    "weights": [0, 0, _OWNER_18, _VALIDATOR_41, _U64_MAX - _OWNER_18 - _VALIDATOR_41],
    "burn": 0,
    "recycle": 0,
    "owner": _OWNER_18,
    "validator": _VALIDATOR_41,
    "miner": _U64_MAX - _OWNER_18 - _VALIDATOR_41,
    "root_baseline_share": ROOT_BASELINE_SHARE,
    "root_share": min(ROOT_BASELINE_SHARE, _VALIDATOR_41),
    "created_via_lease": False,
}


def dev_wallet(cold: str = "//Alice", hot: str = "//Alice//hot") -> SimpleNamespace:
    """A KeyedWallet-shaped object carrying dev keypairs (no keyfiles)."""
    return SimpleNamespace(
        coldkey=Keypair.create_from_uri(cold),
        coldkeypub=Keypair(ss58_address=Keypair.create_from_uri(cold).ss58_address),
        hotkey=Keypair.create_from_uri(hot),
    )


# Args that compose+plan every registered intent. Values are chosen to pass
# client-side validation; they are not meaningful amounts.
INTENT_SAMPLES: dict[str, dict] = {
    "add_stake": {"hotkey_ss58": BOB_HOT, "netuid": 1, "amount_tao": 1.0},
    "add_stake_limit": {
        "hotkey_ss58": BOB_HOT,
        "netuid": 1,
        "amount_tao": 1.0,
        "limit_price_rao": 10**9,
    },
    "remove_stake": {"hotkey_ss58": BOB_HOT, "netuid": 1, "amount_alpha": 1.0},
    "remove_stake_limit": {
        "hotkey_ss58": BOB_HOT,
        "netuid": 1,
        "amount_alpha": 1.0,
        "limit_price_rao": 10**9,
    },
    "move_stake": {
        "origin_hotkey_ss58": BOB_HOT,
        "origin_netuid": 1,
        "dest_hotkey_ss58": BOB_HOT,
        "dest_netuid": 1,
        "amount_alpha": 1.0,
    },
    "move_swap_stake": {
        "origin_hotkey_ss58": BOB_HOT,
        "origin_netuid": 1,
        "dest_hotkey_ss58": ALICE_HOT,
        "dest_netuid": 2,
        "amount_alpha": 1.0,
    },
    "swap_stake": {
        "hotkey_ss58": BOB_HOT,
        "origin_netuid": 1,
        "dest_netuid": 1,
        "amount_alpha": 1.0,
    },
    "transfer_stake": {
        "dest_coldkey_ss58": BOB,
        "hotkey_ss58": BOB_HOT,
        "origin_netuid": 1,
        "dest_netuid": 1,
        "amount_alpha": 1.0,
    },
    "unstake_all": {"hotkey_ss58": BOB_HOT},
    "unstake_all_alpha": {"hotkey_ss58": BOB_HOT},
    "stake_burn": {"netuid": 1, "amount_tao": 1.0, "limit_price": 10**9},
    "transfer": {"dest_ss58": BOB, "amount_tao": 1.0},
    "transfer_all": {"dest_ss58": BOB},
    "pow_register": {"netuid": 1, "work_block": 1, "nonce": 0, "work_hex": "ab" * 32},
    "burned_register": {"netuid": 1},
    "root_register": {},
    "register_subnet": {},
    "start_call": {"netuid": 1},
    "claim_root": {"subnets": [0]},
    "claim_root_with_hotkey": {"hotkey_ss58": "5GrwvaEF5zXb26Fz9rcQpDWS57CtERHpNehXCPcNoHGKutQY"},
    "swap_hotkey": {"new_hotkey_ss58": BOB_HOT},
    "set_children": {"netuid": 1, "children": [[2**63, BOB_HOT]]},
    "set_childkey_take": {"netuid": 1, "take": 1000},
    "increase_take": {"take": 1000},
    "decrease_take": {"take": 500},
    "set_take": {"take": 1000},
    "serve_axon": {"netuid": 1, "ip": "203.0.113.5", "port": 8091},
    "serve_axon_tls": {
        "netuid": 1,
        "ip": "203.0.113.5",
        "port": 8091,
        "certificate": "0x" + "ab" * 32,
    },
    "serve_prometheus": {"netuid": 1, "ip": "203.0.113.5", "port": 9090},
    "set_service": {"netuid": 1, "url": "https://example.com/services.json"},
    "reset_axon": {"netuid": 1},
    "set_weights": {"netuid": 1, "uids": [0], "weights": [1.0]},
    "commit_weights": {"netuid": 1, "uids": [0], "weights": [1.0]},
    "reveal_weights": {"netuid": 1, "uids": [0], "weights": [1.0], "salt": [1, 2, 3]},
    "commit_weight_hash": {"netuid": 1, "commit_hash": "0x" + "ab" * 32},
    "set_mech_weight_delegate": {"netuid": 1, "delegate": BOB},
    "set_channel_commitment": {"netuid": 1, "data": "hello", "max_burn_tao": 1},
    "set_commit_burn": {"netuid": 1, "name": "enabled", "value": "true"},
    "add_proxy": {"delegate_ss58": BOB, "proxy_type": "Transfer"},
    "remove_proxy": {"delegate_ss58": BOB, "proxy_type": "Transfer"},
    "remove_proxies": {},
    "create_pure_proxy": {},
    "kill_pure_proxy": {"spawner_ss58": BOB},
    "announce_proxy_call": {
        "real_ss58": ALICE,
        "call_hash": "0x" + "ab" * 32,
    },
    "remove_proxy_announcement": {
        "real_ss58": ALICE,
        "call_hash": "0x" + "ab" * 32,
    },
    "reject_proxy_announcement": {
        "delegate_ss58": BOB,
        "call_hash": "0x" + "ab" * 32,
    },
    "execute_proxy_announced": {
        "delegate_ss58": BOB,
        "real_ss58": ALICE,
        "inner_op": "transfer",
        "inner_args": {"dest_ss58": BOB, "amount_tao": 0.1},
    },
    "batch": {
        "intents": [
            {"op": "transfer", "dest_ss58": BOB, "amount_tao": 0.5},
            {"op": "add_stake", "hotkey_ss58": BOB_HOT, "netuid": 1, "amount_tao": 1.0},
        ]
    },
    "swap_coldkey": {"new_coldkey_ss58": BOB},
    "swap_coldkey_announced": {"new_coldkey_ss58": BOB},
    "clear_coldkey_swap_announcement": {},
    "release_own_coldkey_swap_destination_reservation": {},
    "dispute_coldkey_swap": {},
    "allow_coldkey_swap_from": {"source_coldkey_ss58": BOB},
    "set_hyperparameter": {"netuid": 1, "name": "immunity_period", "value": 42},
    "set_subnet_emission_weights": {
        "netuid": 1,
        "slots": ["owner"],
        "values": ["10%"],
        "renormalize": True,
    },
    "set_identity": {"name": "verify"},
    "set_subnet_identity": {"netuid": 1, "subnet_name": "verify"},
    "trim_subnet": {"netuid": 1, "max_n": 64},
    "trim_null_subnet_batch": {"netuid": 1, "target": 64},
    "update_symbol": {"netuid": 1, "symbol": "β"},
    "set_mechanism_count": {"netuid": 1, "mechanism_count": 2},
    "register_leased_network": {"emissions_share": 20, "end_block": 10**9},
    "terminate_lease": {"lease_id": 0},
    "set_auto_stake": {"netuid": 1, "hotkey_ss58": BOB_HOT},
    "set_root_claim_threshold": {"threshold": 0.0005},
    "set_subnet_emission_enabled": {"netuids": [1], "enabled": True},
    "set_subnet_gamma_emission_whitelisted": {"netuid": 1, "whitelisted": True},
    "lock_stake": {"netuid": 1, "amount_alpha": 1.0},
    "move_lock": {"netuid": 1, "destination_hotkey_ss58": BOB_HOT},
    "set_perpetual_lock": {"netuid": 1, "enabled": True},
    "set_reject_locked_alpha": {"enabled": True},
    "set_reject_staking_hotkey_growth": {"enabled": True},
    "stake_into_basket": {"hotkey_ss58": BOB_HOT, "amount_tao": 1.0},
    "redeem_basket": {"hotkey_ss58": BOB_HOT, "shares": 1.0, "min_tao_out": 0.5},
    "swap_basket": {"hotkey_ss58": BOB_HOT, "origin_netuid": 1, "dest_netuid": 0, "amount": 1.0},
    "swap_basket_many": {
        "hotkey_ss58": BOB_HOT,
        "legs": [
            {"origin_netuid": 1, "dest_netuid": 0, "amount": 1.0},
            {"origin_netuid": 0, "dest_netuid": 2, "amount": 0.5, "min_amount_out": 0.4},
        ],
    },
    "add_collateral": {"netuid": 1, "amount_alpha": 1.0},
    "set_min_collateral": {"netuid": 1, "min_alpha": 1.0},
    # Lending: sized to the quotes FakeSubstrate answers (see DEFAULT_RUNTIME).
    "open_short": {"netuid": 1, "alpha": 1.0},
    "open_short_with_root_stake": {
        "netuid": 1,
        "alpha": 1.0,
        "hotkey_ss58": BOB_HOT,
    },
    "close_short": {"netuid": 1},
    "open_long": {"netuid": 1, "tao": 1.0, "hotkey_ss58": BOB_HOT},
    "close_long": {"netuid": 1},
    "open_buy_long": {"netuid": 1, "tao": 1.0, "hotkey_ss58": BOB_HOT},
    "close_buy_long": {"netuid": 1},
    "set_shorting_enabled": {"enabled": True},
    "set_longing_enabled": {"enabled": True},
    "set_buy_longing_enabled": {"enabled": True},
    "set_short_funding": {"kind": "mint"},
    "set_short_yield_per_root_proportion": {"multiplier": 2},
    "set_long_yield_per_root_proportion": {"multiplier": 2},
    "set_short_params": {"cover_bps": 50_000},
    "set_long_params": {"dump_cover_bps": 20_000, "apr_bps": 2_000, "rate_cap_bps": 20_000},
    "set_lending_params": {"apr_bps": 1_000},
    "mint_gamma": {"netuid": 1, "hotkey_ss58": BOB_HOT, "amount_tao": 1.0},
    "mint_gamma_with_stake": {
        "netuid": 1,
        "hotkey_ss58": BOB_HOT,
        "origin_hotkey_ss58": ALICE_HOT,
        "amount_alpha": 1.0,
    },
    "move_gamma": {
        "netuid": 1,
        "origin_hotkey_ss58": ALICE_HOT,
        "destination_hotkey_ss58": BOB_HOT,
        "amount_gamma": "all",
    },
    "close_gamma_deposit": {"netuid": 1, "hotkey_ss58": BOB_HOT},
    "set_gamma_deposit_daily_spend_cap": {
        "netuid": 1,
        "hotkey_ss58": BOB_HOT,
        "daily_spend_cap_gamma": 10,
    },
    "spend_gamma": {"netuid": 1, "service_hotkey_ss58": BOB_HOT, "amount_gamma": 0.5},
    "deposit_gamma": {"netuid": 1, "hotkey_ss58": ALICE_HOT, "amount_gamma": 0.5},
    "withdraw_gamma": {"netuid": 1, "hotkey_ss58": ALICE_HOT, "amount_gamma": "all"},
    "transfer_gamma": {
        "netuid": 1,
        "dest_coldkey_ss58": BOB,
        "amount_gamma": 0.5,
        "origin_hotkey_ss58": ALICE_HOT,
    },
    "transfer_tusd": {"dest_ss58": BOB, "amount_tusd": 25},
    "swap_pool": {"sell": "tusd", "amount": 400},
    "add_pool_liquidity": {"amount_tao": 1.0, "amount_tusd": 400},
    "remove_pool_liquidity": {"part": "all"},
    "bridge_out": {
        "bridge": 8453,
        "pay_with": "tusd",
        "amount": 100,
        "receive": "stable",
        "to_address": "0x" + "ab" * 20,
    },
    "create_crowdloan": {
        "deposit_tao": 100,
        "min_contribution_tao": 1,
        "cap_tao": 1000,
        "end": 10**9,
        "target_ss58": BOB,
    },
    "contribute_crowdloan": {"crowdloan_id": 0, "amount_tao": 1.0},
    "finalize_crowdloan": {"crowdloan_id": 0},
    "refund_crowdloan": {"crowdloan_id": 0},
    "dissolve_crowdloan": {"crowdloan_id": 0},
    "withdraw_crowdloan": {"crowdloan_id": 0},
    "update_crowdloan_cap": {"crowdloan_id": 0, "new_cap_tao": 2000},
    "update_crowdloan_end": {"crowdloan_id": 0, "new_end": 10**9},
    "update_crowdloan_min_contribution": {"crowdloan_id": 0, "new_min_contribution_tao": 2},
    "set_crowdloan_max_contribution": {"crowdloan_id": 0, "new_max_contribution_tao": 50},
    "multisig_threshold_1": {
        "other_signatories": [BOB],
        "call": {"op": "transfer", "dest_ss58": BOB, "amount_tao": 0.1},
    },
    "multisig_execute": {
        "threshold": 2,
        "other_signatories": [BOB],
        "call": {"op": "transfer", "dest_ss58": BOB, "amount_tao": 0.1},
    },
    "multisig_approve": {
        "threshold": 2,
        "other_signatories": [BOB],
        "call": {"op": "transfer", "dest_ss58": BOB, "amount_tao": 0.1},
    },
    "multisig_cancel": {
        "threshold": 2,
        "other_signatories": [BOB],
        "call": {"op": "transfer", "dest_ss58": BOB, "amount_tao": 0.1},
        "timepoint": {"height": 1, "index": 0},
        "call_hash": "0x" + "11" * 32,
    },
    "fund_evm_key": {"evm_address": "0x" + "11" * 20, "amount_tao": 1.0},
    "evm_withdraw": {"amount_tao": 1.0},
    "associate_hotkey": {"hotkey_ss58": BOB_HOT},
    "disassociate_hotkey": {"hotkey_ss58": BOB_HOT},
    "remark": {"remark": "subnet 1 channel claim"},
    "associate_evm_key": {
        "netuid": 1,
        "evm_key": "0x" + "11" * 20,
        "block_number": 1,
        "signature": "0x" + "22" * 65,
    },
}


# Params to dispatch every registered read against the FakeSubstrate.
READ_SAMPLES: dict[str, dict] = {
    "accepts_locked_alpha": {"coldkey_ss58": ALICE},
    "alpha_price": {"netuid": 1},
    "alpha_prices": {},
    "associated_evm_key": {"netuid": 1, "uid": 0},
    "auto_stake": {"coldkey_ss58": ALICE, "netuid": 1},
    "auto_stake_all": {"coldkey_ss58": ALICE},
    "balance": {"coldkey_ss58": ALICE},
    "balances": {"coldkey_ss58s": [ALICE, BOB]},
    "basket_position": {"hotkey_ss58": ALICE_HOT, "coldkey_ss58": ALICE},
    "block_info": {"block": 100},
    "block_time": {},
    "blocks_since_last_step": {"netuid": 1},
    "blocks_since_last_update": {"netuid": 1, "uid": 0},
    "blocks_until_next_epoch": {"netuid": 1},
    "bonds": {"netuid": 1},
    "burn": {"netuid": 1},
    "children": {"hotkey_ss58": ALICE_HOT, "netuid": 1},
    "childkey_threshold_suspended": {"hotkey_ss58": ALICE_HOT},
    "coldkey_lock": {"coldkey_ss58": ALICE, "netuid": 1},
    "collateral_policy": {"netuid": 1},
    "miner_collateral": {"netuid": 1, "hotkey_ss58": ALICE_HOT},
    "subnet_collateral": {"netuid": 1},
    "gamma_deposit": {"netuid": 1, "hotkey_ss58": BOB_HOT},
    "gamma_deposits": {"coldkey_ss58": ALICE},
    "gamma_balances": {"coldkey_ss58": ALICE},
    "gamma_spent": {"netuid": 1, "service_hotkey_ss58": BOB_HOT, "hotkey_ss58": ALICE_HOT},
    "quote_mint_gamma": {"netuid": 1, "amount_tao": 1.0},
    "quote_mint_gamma_with_stake": {"netuid": 1, "amount_alpha": 1.0},
    "tusd_balance": {"coldkey_ss58": ALICE},
    "canonical_pool": {},
    "pool_shares": {"coldkey_ss58": ALICE},
    "quote_pool_swap": {"sell": "tao", "amount": 1.0},
    "bridges": {},
    "rails_tokens": {},
    "rails_baskets": {"bridge": 8453},
    "rails_markets": {"bridge": 8453},
    "bridge_order": {"bridge": 8453, "nonce": 0},
    "bridge_limits": {"bridge": 8453, "netuid": 1, "basket": 1},
    "credits_spent": {
        "netuid": 1,
        "service_hotkey_ss58": BOB_HOT,
        "chain_id": 8453,
        "payer_address": "0x" + "ab" * 20,
    },
    "tao_usd_price": {},
    "services": {"netuid": 1},
    "coldkey_swap_announcement": {"coldkey_ss58": ALICE},
    "commit_reveal_enabled": {"netuid": 1},
    "commitment": {"netuid": 1, "hotkey_ss58": ALICE_HOT},
    "commitments": {"netuid": 1},
    "channel_commitment": {"netuid": 1, "hotkey_ss58": ALICE_HOT},
    "commit_burn": {"netuid": 1},
    "mech_weight_delegate": {"netuid": 1, "hotkey_ss58": ALICE_HOT},
    "crowdloan": {"crowdloan_id": 0},
    "crowdloan_contributors": {"crowdloan_id": 0},
    "crowdloans": {},
    "delegate": {"hotkey_ss58": ALICE_HOT},
    "delegate_take": {"hotkey_ss58": ALICE_HOT},
    "delegated": {"coldkey_ss58": ALICE},
    "delegates": {},
    "difficulty": {"netuid": 1},
    "epoch_status": {"netuid": 1},
    "existential_deposit": {},
    "hotkey_conviction": {"hotkey_ss58": ALICE_HOT, "netuid": 1},
    "hotkey_identities": {"hotkey_ss58s": [ALICE_HOT]},
    "hotkey_owner": {"hotkey_ss58": ALICE_HOT},
    "identity": {"coldkey_ss58": ALICE},
    "immunity_period": {"netuid": 1},
    "is_delegate": {"hotkey_ss58": ALICE_HOT},
    "is_fast_blocks": {},
    "lease": {"lease_id": 0},
    "leases": {},
    "lending_market": {"netuid": 1},
    "lending_params": {},
    "long_position": {"netuid": 1, "coldkey_ss58": ALICE},
    "long_positions": {"coldkey_ss58": ALICE},
    "buy_long_position": {"netuid": 1, "coldkey_ss58": ALICE},
    "buy_long_positions": {"coldkey_ss58": ALICE},
    "quote_close_buy_long": {"netuid": 1, "coldkey_ss58": ALICE},
    "quote_open_buy_long": {"netuid": 1, "amount_tao": 1.0},
    "quote_close_long": {"netuid": 1, "coldkey_ss58": ALICE},
    "quote_close_short": {"netuid": 1, "coldkey_ss58": ALICE},
    "quote_open_long": {"netuid": 1, "amount_tao": 1.0},
    "quote_open_short": {"netuid": 1, "amount_alpha": 1.0},
    "short_position": {"netuid": 1, "coldkey_ss58": ALICE},
    "short_positions": {"coldkey_ss58": ALICE},
    "locks_for_coldkey": {"coldkey_ss58": ALICE},
    "locks_for_hotkey": {"hotkey_ss58": ALICE_HOT, "netuid": 1},
    "max_weight_limit": {"netuid": 1},
    "mechanism_count": {"netuid": 1},
    "mechanism_emission_split": {"netuid": 1},
    "metagraph": {"netuid": 1},
    "mev_shield_next_key": {},
    "min_allowed_weights": {"netuid": 1},
    "most_convicted_hotkey": {"netuid": 1},
    "multisig": {"account_ss58": ALICE, "call_hash": "0x" + "ab" * 32},
    "netuids_for_hotkey": {"hotkey_ss58": ALICE_HOT},
    "neurons": {"netuid": 1},
    "next_epoch_start_block": {"netuid": 1},
    "owned_hotkeys": {"coldkey_ss58": ALICE},
    "parents": {"hotkey_ss58": ALICE_HOT, "netuid": 1},
    "pending_children": {"hotkey_ss58": ALICE_HOT, "netuid": 1},
    "proxies": {"coldkey_ss58": ALICE},
    "proxy_announcements": {"delegate_ss58": ALICE},
    "quote_stake": {"netuid": 1, "amount_tao": 1.0},
    "quote_unstake": {"netuid": 1, "amount_alpha": 1.0},
    "reveal_period": {"netuid": 1},
    "revealed_commitment": {"netuid": 1, "hotkey_ss58": ALICE_HOT},
    "root_basket_owed": {"coldkey_ss58": ALICE},
    "root_basket_portfolio": {"coldkey_ss58": ALICE},
    "root_basket_owed_breakdown": {"coldkey_ss58": ALICE},
    "root_basket_total_nav": {},
    "root_baskets": {},
    "root_claim_threshold": {},
    "stake": {"coldkey_ss58": ALICE, "hotkey_ss58": ALICE_HOT, "netuid": 1},
    "stake_availability": {"coldkey_ss58": ALICE, "netuid": 1},
    "stake_availability_for_coldkey": {"coldkey_ss58": ALICE, "netuids": [1]},
    "stake_for_coldkey": {"coldkey_ss58": ALICE},
    "stake_for_coldkeys": {"coldkey_ss58s": [ALICE, BOB]},
    "stake_value_for_coldkey": {"coldkey_ss58": ALICE},
    "stake_value_for_coldkeys": {"coldkey_ss58s": [ALICE, BOB]},
    "staking_hotkeys": {"coldkey_ss58": ALICE},
    "subnet": {"netuid": 1},
    "subnet_state": {"netuid": 1},
    "subnet_states": {},
    "subnet_convictions": {"netuid": 1},
    "subnet_emission_enabled": {"netuid": 1},
    "subnet_gamma_emission_whitelisted": {"netuid": 1},
    "subnet_emission_weights": {"netuid": 1},
    "subnet_hyperparameters": {"netuid": 1},
    "subnet_identity": {"netuid": 1},
    "subnet_names": {},
    "subnet_registration_cost": {},
    "subnet_start_schedule": {"netuid": 1},
    "subnet_tao_flows": {},
    "subnets": {},
    "timelocked_weight_commits": {"netuid": 1},
    "timestamp": {},
    "token_symbols": {},
    "total_alpha_staked": {"netuid": 1},
    "tx_rate_limit": {},
    "uid": {"hotkey_ss58": ALICE_HOT, "netuid": 1},
    "basket_trading_status": {"hotkey_ss58": ALICE_HOT},
    "basket_redeem_preview": {"hotkey_ss58": ALICE_HOT, "coldkey_ss58": ALICE},
    "validator_basket": {"hotkey_ss58": ALICE_HOT},
    "validator_basket_nav": {"hotkey_ss58": ALICE_HOT},
    "validator_basket_summary": {"hotkey_ss58": ALICE_HOT},
    "weights": {"netuid": 1},
    "weights_rate_limit": {"netuid": 1},
}


# Account-aware order authorization preserves the complete economic schema.
_ORDER_SAMPLE = {
    "V1": {
        "signer": ALICE,
        "hotkey": ALICE_HOT,
        "netuid": 1,
        "order_type": "LimitBuy",
        "amount": 1000000,
        "limit_price": 1000000000,
        "expiry": 2000000000000,
        "fee_rate": 0,
        "fee_recipient": BOB,
        "relayer": None,
        "max_slippage": None,
        "chain_id": 42,
        "partial_fills_enabled": False,
    }
}
INTENT_SAMPLES.update(
    {
        "authorize_order": {"nonce": 1, "order": _ORDER_SAMPLE},
        "cancel_order": {"nonce": 1, "order": _ORDER_SAMPLE},
        "execute_orders": {
            "orders": [
                {
                    "order": {"Authorized": {"nonce": 1, "terms": _ORDER_SAMPLE}},
                    "signature": "AccountApproved",
                    "partial_fill": None,
                }
            ]
        },
    }
)

INTENT_SAMPLES["execute_batched_orders"] = {**INTENT_SAMPLES["execute_orders"], "netuid": 1}


def seed_gamma(substrate, owner: str, signer_hotkey: str = ALICE_HOT) -> None:
    """Gamma deposits of ``owner`` at the samples' hotkeys (the one at ``BOB_HOT`` empty, so it
    can close) and at ``signer_hotkey``, which signs the spend sample, a service at
    ``BOB_HOT`` to spend at, and a gamma balance of ``owner``."""
    deposits = {}
    for hotkey, balance in ((ALICE_HOT, 10**9), (signer_hotkey, 10**9), (BOB_HOT, 0)):
        deposits[hotkey] = {"coldkey": owner, "balance": balance, "daily_spend_cap": None}
        substrate.seed("SubtensorModule", "GammaDeposits", [1, hotkey], deposits[hotkey])
    substrate.seed("SubtensorModule", "Services", [1, BOB_HOT], {"url": "https://a.example"})
    substrate.seed("SubtensorModule", "GammaBalances", [1, owner], 10**9)

    def info(params):
        deposit = deposits.get(params[1])
        if deposit is None:
            return None
        return {
            "netuid": 1,
            "hotkey": params[1],
            "deposit": deposit,
            "spendable": deposit["balance"],
        }

    substrate.seed_runtime("GammaRuntimeApi", "get_gamma_deposit", info)
