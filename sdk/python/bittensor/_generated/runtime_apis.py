"""Generated from runtime metadata by codegen. DO NOT EDIT BY HAND.

Regenerate with: python -m codegen <ws-endpoint>

Runtime API method descriptors: unpack into substrate.runtime_call.
"""
from typing import NamedTuple


class Method(NamedTuple):
    """A (container, name) pair; unpack into query/constant calls."""

    container: str
    name: str


class AccountNonceApi:
    account_nonce = Method('AccountNonceApi', 'account_nonce')

class AuraApi:
    slot_duration = Method('AuraApi', 'slot_duration')
    authorities = Method('AuraApi', 'authorities')

class BabeApi:
    configuration = Method('BabeApi', 'configuration')
    current_epoch_start = Method('BabeApi', 'current_epoch_start')
    current_epoch = Method('BabeApi', 'current_epoch')
    next_epoch = Method('BabeApi', 'next_epoch')
    generate_key_ownership_proof = Method('BabeApi', 'generate_key_ownership_proof')
    submit_report_equivocation_unsigned_extrinsic = Method('BabeApi', 'submit_report_equivocation_unsigned_extrinsic')

class BetaBasketRuntimeApi:
    get_root_basket_owed = Method('BetaBasketRuntimeApi', 'get_root_basket_owed')
    get_basket_payout = Method('BetaBasketRuntimeApi', 'get_basket_payout')
    get_validator_basket_nav = Method('BetaBasketRuntimeApi', 'get_validator_basket_nav')
    get_validator_basket = Method('BetaBasketRuntimeApi', 'get_validator_basket')
    get_root_basket_total_nav = Method('BetaBasketRuntimeApi', 'get_root_basket_total_nav')
    get_validator_basket_summary = Method('BetaBasketRuntimeApi', 'get_validator_basket_summary')
    get_all_validator_baskets = Method('BetaBasketRuntimeApi', 'get_all_validator_baskets')
    get_root_basket_positions = Method('BetaBasketRuntimeApi', 'get_root_basket_positions')
    get_basket_position = Method('BetaBasketRuntimeApi', 'get_basket_position')
    get_root_basket_portfolio = Method('BetaBasketRuntimeApi', 'get_root_basket_portfolio')
    get_beta_pricing = Method('BetaBasketRuntimeApi', 'get_beta_pricing')
    get_all_beta_pricing = Method('BetaBasketRuntimeApi', 'get_all_beta_pricing')
    get_beta_index = Method('BetaBasketRuntimeApi', 'get_beta_index')
    get_beta_position = Method('BetaBasketRuntimeApi', 'get_beta_position')
    get_beta_portfolio = Method('BetaBasketRuntimeApi', 'get_beta_portfolio')
    get_basket_trading_status = Method('BetaBasketRuntimeApi', 'get_basket_trading_status')
    get_basket_claim_preview = Method('BetaBasketRuntimeApi', 'get_basket_claim_preview')
    get_root_basket_claim_previews = Method('BetaBasketRuntimeApi', 'get_root_basket_claim_previews')
    get_basket_redeem_preview = Method('BetaBasketRuntimeApi', 'get_basket_redeem_preview')

class BlockBuilder:
    apply_extrinsic = Method('BlockBuilder', 'apply_extrinsic')
    finalize_block = Method('BlockBuilder', 'finalize_block')
    inherent_extrinsics = Method('BlockBuilder', 'inherent_extrinsics')
    check_inherents = Method('BlockBuilder', 'check_inherents')

class ContractsApi:
    call = Method('ContractsApi', 'call')
    instantiate = Method('ContractsApi', 'instantiate')
    upload_code = Method('ContractsApi', 'upload_code')
    get_storage = Method('ContractsApi', 'get_storage')

class ConvertTransactionRuntimeApi:
    convert_transaction = Method('ConvertTransactionRuntimeApi', 'convert_transaction')

class Core:
    version = Method('Core', 'version')
    execute_block = Method('Core', 'execute_block')
    initialize_block = Method('Core', 'initialize_block')

class DelegateInfoRuntimeApi:
    get_delegates = Method('DelegateInfoRuntimeApi', 'get_delegates')
    get_delegate = Method('DelegateInfoRuntimeApi', 'get_delegate')
    get_delegated = Method('DelegateInfoRuntimeApi', 'get_delegated')

class EthereumRuntimeRPCApi:
    chain_id = Method('EthereumRuntimeRPCApi', 'chain_id')
    account_basic = Method('EthereumRuntimeRPCApi', 'account_basic')
    gas_price = Method('EthereumRuntimeRPCApi', 'gas_price')
    account_code_at = Method('EthereumRuntimeRPCApi', 'account_code_at')
    author = Method('EthereumRuntimeRPCApi', 'author')
    storage_at = Method('EthereumRuntimeRPCApi', 'storage_at')
    call = Method('EthereumRuntimeRPCApi', 'call')
    create = Method('EthereumRuntimeRPCApi', 'create')
    current_block = Method('EthereumRuntimeRPCApi', 'current_block')
    current_receipts = Method('EthereumRuntimeRPCApi', 'current_receipts')
    current_transaction_statuses = Method('EthereumRuntimeRPCApi', 'current_transaction_statuses')
    current_all = Method('EthereumRuntimeRPCApi', 'current_all')
    extrinsic_filter = Method('EthereumRuntimeRPCApi', 'extrinsic_filter')
    elasticity = Method('EthereumRuntimeRPCApi', 'elasticity')
    gas_limit_multiplier_support = Method('EthereumRuntimeRPCApi', 'gas_limit_multiplier_support')
    pending_block = Method('EthereumRuntimeRPCApi', 'pending_block')
    initialize_pending_block = Method('EthereumRuntimeRPCApi', 'initialize_pending_block')

class GammaRuntimeApi:
    get_gamma_deposit = Method('GammaRuntimeApi', 'get_gamma_deposit')
    get_gamma_deposits_for_coldkey = Method('GammaRuntimeApi', 'get_gamma_deposits_for_coldkey')
    sim_mint_gamma = Method('GammaRuntimeApi', 'sim_mint_gamma')
    sim_mint_gamma_with_stake = Method('GammaRuntimeApi', 'sim_mint_gamma_with_stake')
    get_gamma_balances = Method('GammaRuntimeApi', 'get_gamma_balances')

class GenesisBuilder:
    build_state = Method('GenesisBuilder', 'build_state')
    get_preset = Method('GenesisBuilder', 'get_preset')
    preset_names = Method('GenesisBuilder', 'preset_names')

class GrandpaApi:
    grandpa_authorities = Method('GrandpaApi', 'grandpa_authorities')
    submit_report_equivocation_unsigned_extrinsic = Method('GrandpaApi', 'submit_report_equivocation_unsigned_extrinsic')
    generate_key_ownership_proof = Method('GrandpaApi', 'generate_key_ownership_proof')
    current_set_id = Method('GrandpaApi', 'current_set_id')

class LendingRuntimeApi:
    params = Method('LendingRuntimeApi', 'params')
    market = Method('LendingRuntimeApi', 'market')
    market_v2 = Method('LendingRuntimeApi', 'market_v2')
    position = Method('LendingRuntimeApi', 'position')
    positions_of = Method('LendingRuntimeApi', 'positions_of')
    quote_open_short = Method('LendingRuntimeApi', 'quote_open_short')
    quote_close_short = Method('LendingRuntimeApi', 'quote_close_short')
    long_params = Method('LendingRuntimeApi', 'long_params')
    long_position = Method('LendingRuntimeApi', 'long_position')
    longs_of = Method('LendingRuntimeApi', 'longs_of')
    quote_open_long = Method('LendingRuntimeApi', 'quote_open_long')
    quote_close_long = Method('LendingRuntimeApi', 'quote_close_long')
    buy_long_position = Method('LendingRuntimeApi', 'buy_long_position')
    buy_longs_of = Method('LendingRuntimeApi', 'buy_longs_of')
    quote_open_buy_long = Method('LendingRuntimeApi', 'quote_open_buy_long')
    quote_close_buy_long = Method('LendingRuntimeApi', 'quote_close_buy_long')

class LiquidityBookApi:
    quote_tusd_for_tao = Method('LiquidityBookApi', 'quote_tusd_for_tao')
    quote_tao_for_tusd = Method('LiquidityBookApi', 'quote_tao_for_tusd')
    spot_price = Method('LiquidityBookApi', 'spot_price')
    twap_price = Method('LiquidityBookApi', 'twap_price')

class Metadata:
    metadata = Method('Metadata', 'metadata')
    metadata_at_version = Method('Metadata', 'metadata_at_version')
    metadata_versions = Method('Metadata', 'metadata_versions')

class NeuronInfoRuntimeApi:
    get_neurons = Method('NeuronInfoRuntimeApi', 'get_neurons')
    get_neuron = Method('NeuronInfoRuntimeApi', 'get_neuron')
    get_neurons_lite = Method('NeuronInfoRuntimeApi', 'get_neurons_lite')
    get_neuron_lite = Method('NeuronInfoRuntimeApi', 'get_neuron_lite')

class OffchainWorkerApi:
    offchain_worker = Method('OffchainWorkerApi', 'offchain_worker')

class PqConsensusApi:
    pq_aura_from_slot = Method('PqConsensusApi', 'pq_aura_from_slot')
    pending_aura_authorities = Method('PqConsensusApi', 'pending_aura_authorities')
    aura_authorities = Method('PqConsensusApi', 'aura_authorities')

class PqGrandpaConsensusApi:
    pq_aura_from_slot = Method('PqGrandpaConsensusApi', 'pq_aura_from_slot')
    pq_grandpa_from_set_id = Method('PqGrandpaConsensusApi', 'pq_grandpa_from_set_id')
    pq_grandpa_authorities = Method('PqGrandpaConsensusApi', 'pq_grandpa_authorities')

class ProxyFilterRuntimeApi:
    get_proxy_types = Method('ProxyFilterRuntimeApi', 'get_proxy_types')
    get_proxy_filters = Method('ProxyFilterRuntimeApi', 'get_proxy_filters')

class RailsApi:
    quote_order = Method('RailsApi', 'quote_order')
    quote_bridge_out = Method('RailsApi', 'quote_bridge_out')
    alpha_rate = Method('RailsApi', 'alpha_rate')
    relayable = Method('RailsApi', 'relayable')
    hub_identity = Method('RailsApi', 'hub_identity')
    bridge_authorities = Method('RailsApi', 'bridge_authorities')
    bridge_limits = Method('RailsApi', 'bridge_limits')
    bridge_limit_available = Method('RailsApi', 'bridge_limit_available')
    chain_escrow = Method('RailsApi', 'chain_escrow')
    bridge_escrow = Method('RailsApi', 'bridge_escrow')
    basket_rate = Method('RailsApi', 'basket_rate')
    basket_stakes = Method('RailsApi', 'basket_stakes')
    basket_idle = Method('RailsApi', 'basket_idle')
    markets = Method('RailsApi', 'markets')
    baskets = Method('RailsApi', 'baskets')
    tao_vault = Method('RailsApi', 'tao_vault')
    basket_limit_available = Method('RailsApi', 'basket_limit_available')

class SessionKeys:
    generate_session_keys = Method('SessionKeys', 'generate_session_keys')
    decode_session_keys = Method('SessionKeys', 'decode_session_keys')

class ShieldApi:
    try_decode_shielded_tx = Method('ShieldApi', 'try_decode_shielded_tx')
    is_shielded_using_current_key = Method('ShieldApi', 'is_shielded_using_current_key')
    try_unshield_tx = Method('ShieldApi', 'try_unshield_tx')
    carrier_dispatched = Method('ShieldApi', 'carrier_dispatched')

class StakeInfoRuntimeApi:
    get_stake_info_for_coldkey = Method('StakeInfoRuntimeApi', 'get_stake_info_for_coldkey')
    get_stake_info_for_coldkeys = Method('StakeInfoRuntimeApi', 'get_stake_info_for_coldkeys')
    get_stake_info_for_hotkey_coldkey_netuid = Method('StakeInfoRuntimeApi', 'get_stake_info_for_hotkey_coldkey_netuid')
    get_stake_availability_for_coldkeys = Method('StakeInfoRuntimeApi', 'get_stake_availability_for_coldkeys')
    get_stake_fee = Method('StakeInfoRuntimeApi', 'get_stake_fee')
    get_coldkey_lock = Method('StakeInfoRuntimeApi', 'get_coldkey_lock')
    get_hotkey_conviction = Method('StakeInfoRuntimeApi', 'get_hotkey_conviction')
    get_most_convicted_hotkey_on_subnet = Method('StakeInfoRuntimeApi', 'get_most_convicted_hotkey_on_subnet')

class SubnetInfoRuntimeApi:
    get_subnet_info = Method('SubnetInfoRuntimeApi', 'get_subnet_info')
    get_subnets_info = Method('SubnetInfoRuntimeApi', 'get_subnets_info')
    get_subnet_info_v2 = Method('SubnetInfoRuntimeApi', 'get_subnet_info_v2')
    get_subnets_info_v2 = Method('SubnetInfoRuntimeApi', 'get_subnets_info_v2')
    get_subnet_hyperparams = Method('SubnetInfoRuntimeApi', 'get_subnet_hyperparams')
    get_subnet_hyperparams_v2 = Method('SubnetInfoRuntimeApi', 'get_subnet_hyperparams_v2')
    get_all_dynamic_info = Method('SubnetInfoRuntimeApi', 'get_all_dynamic_info')
    get_all_metagraphs = Method('SubnetInfoRuntimeApi', 'get_all_metagraphs')
    get_metagraph = Method('SubnetInfoRuntimeApi', 'get_metagraph')
    get_all_mechagraphs = Method('SubnetInfoRuntimeApi', 'get_all_mechagraphs')
    get_mechagraph = Method('SubnetInfoRuntimeApi', 'get_mechagraph')
    get_dynamic_info = Method('SubnetInfoRuntimeApi', 'get_dynamic_info')
    get_subnet_state = Method('SubnetInfoRuntimeApi', 'get_subnet_state')
    get_selective_metagraph = Method('SubnetInfoRuntimeApi', 'get_selective_metagraph')
    get_coldkey_auto_stake_hotkey = Method('SubnetInfoRuntimeApi', 'get_coldkey_auto_stake_hotkey')
    get_selective_mechagraph = Method('SubnetInfoRuntimeApi', 'get_selective_mechagraph')
    get_subnet_to_prune = Method('SubnetInfoRuntimeApi', 'get_subnet_to_prune')
    get_subnet_account_id = Method('SubnetInfoRuntimeApi', 'get_subnet_account_id')
    get_next_epoch_start_block = Method('SubnetInfoRuntimeApi', 'get_next_epoch_start_block')
    get_block_emission = Method('SubnetInfoRuntimeApi', 'get_block_emission')
    get_subnet_hyperparams_v3 = Method('SubnetInfoRuntimeApi', 'get_subnet_hyperparams_v3')
    get_subnet_emission_weights = Method('SubnetInfoRuntimeApi', 'get_subnet_emission_weights')
    get_subnet_emission_weights_v2 = Method('SubnetInfoRuntimeApi', 'get_subnet_emission_weights_v2')
    get_credited_flow = Method('SubnetInfoRuntimeApi', 'get_credited_flow')
    get_all_credited_flow = Method('SubnetInfoRuntimeApi', 'get_all_credited_flow')
    get_emission_gate_info = Method('SubnetInfoRuntimeApi', 'get_emission_gate_info')
    get_all_emission_gate_info = Method('SubnetInfoRuntimeApi', 'get_all_emission_gate_info')
    get_flow_params = Method('SubnetInfoRuntimeApi', 'get_flow_params')

class SubnetRegistrationRuntimeApi:
    get_network_registration_cost = Method('SubnetRegistrationRuntimeApi', 'get_network_registration_cost')
    get_commit_burn = Method('SubnetRegistrationRuntimeApi', 'get_commit_burn')
    get_channel_commitment = Method('SubnetRegistrationRuntimeApi', 'get_channel_commitment')
    get_mech_weight_delegate = Method('SubnetRegistrationRuntimeApi', 'get_mech_weight_delegate')

class SwapRuntimeApi:
    current_alpha_price = Method('SwapRuntimeApi', 'current_alpha_price')
    current_alpha_price_all = Method('SwapRuntimeApi', 'current_alpha_price_all')
    sim_swap_tao_for_alpha = Method('SwapRuntimeApi', 'sim_swap_tao_for_alpha')
    sim_swap_alpha_for_tao = Method('SwapRuntimeApi', 'sim_swap_alpha_for_tao')

class TaggedTransactionQueue:
    validate_transaction = Method('TaggedTransactionQueue', 'validate_transaction')

class TaoRemovalRuntimeApi:
    get_total_tao_burned = Method('TaoRemovalRuntimeApi', 'get_total_tao_burned')
    get_total_tao_recycled = Method('TaoRemovalRuntimeApi', 'get_total_tao_recycled')
    get_tao_burned_last_block = Method('TaoRemovalRuntimeApi', 'get_tao_burned_last_block')
    get_tao_recycled_last_block = Method('TaoRemovalRuntimeApi', 'get_tao_recycled_last_block')
    get_tao_removal_mode = Method('TaoRemovalRuntimeApi', 'get_tao_removal_mode')

class TransactionPaymentApi:
    query_info = Method('TransactionPaymentApi', 'query_info')
    query_fee_details = Method('TransactionPaymentApi', 'query_fee_details')
    query_weight_to_fee = Method('TransactionPaymentApi', 'query_weight_to_fee')
    query_length_to_fee = Method('TransactionPaymentApi', 'query_length_to_fee')

class TransactionPaymentCallApi:
    query_call_info = Method('TransactionPaymentCallApi', 'query_call_info')
    query_call_fee_details = Method('TransactionPaymentCallApi', 'query_call_fee_details')
    query_weight_to_fee = Method('TransactionPaymentCallApi', 'query_weight_to_fee')
    query_length_to_fee = Method('TransactionPaymentCallApi', 'query_length_to_fee')
