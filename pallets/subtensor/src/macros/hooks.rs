#![allow(clippy::crate_in_macro_def)]
use frame_support::pallet_macros::pallet_section;

/// A [`pallet_section`] that defines the events for a pallet.
/// This can later be imported into the pallet using [`import_section`].
#[pallet_section]
mod hooks {
    // ================
    // ==== Hooks =====
    // ================
    #[pallet::hooks]
    impl<T: Config> Hooks<BlockNumberFor<T>> for Pallet<T> {
        // ---- Called on the initialization of this pallet. (the order of on_finalize calls is determined in the runtime)
        //
        // # Args:
        // 	* 'n': (BlockNumberFor<T>):
        // 		- The number of the block we are initializing.
        fn on_initialize(block_number: BlockNumberFor<T>) -> Weight {
            // Finalize prior-block burn/recycle rates before any extrinsic can add more.
            let tao_removal_roll_weight = Self::roll_tao_removal_block_counters();
            let all_netuids = Self::get_all_subnet_netuids();
            let hotkey_swap_clean_up_weight =
                Self::clean_up_hotkey_swap_records_for(block_number, &all_netuids);

            let block_step_result = Self::block_step_for(&all_netuids);
            // Advance the paged beta-index sweep right after the block step (deposit
            // queue drained), charging its bounded page into the hook weight.
            let beta_index_sweep_weight = Self::advance_beta_index_sweep_weight();
            // Reserve the larger measured hook envelope once per block. The
            // existing MaxEpochsPerBlock scheduler bounds both consensus modes.
            let null_weight =
                <<T as Config>::WeightInfo as crate::weights::WeightInfo>::block_step();
            let yuma_weight =
                <<T as Config>::WeightInfo as crate::weights::WeightInfo>::block_step_yuma();
            let block_step_weight = Weight::from_parts(
                null_weight.ref_time().max(yuma_weight.ref_time()),
                null_weight.proof_size().max(yuma_weight.proof_size()),
            );
            match block_step_result {
                // The basket flush and each Null epoch report their own weight:
                // a Null epoch's work depends on its mechanism and UID counts.
                Ok(metered_weight) => {
                    // --- If the block step was successful, return the weight.
                    log::debug!("Successfully ran block step.");
                    block_step_weight
                        .saturating_add(metered_weight)
                        .saturating_add(hotkey_swap_clean_up_weight)
                        .saturating_add(beta_index_sweep_weight)
                        .saturating_add(tao_removal_roll_weight)
                }
                Err(e) => {
                    // --- If the block step was unsuccessful, return the weight anyway.
                    log::error!("Error while stepping block: {:?}", e);
                    block_step_weight
                        .saturating_add(hotkey_swap_clean_up_weight)
                        .saturating_add(beta_index_sweep_weight)
                        .saturating_add(tao_removal_roll_weight)
                }
            }
        }

        fn on_runtime_upgrade() -> frame_support::weights::Weight {
            // --- Migrate storage
            let mut weight = frame_support::weights::Weight::from_parts(0, 0);

            // Hex encoded foundation coldkey
            let hex = hex_literal::hex![
                "feabaafee293d3b76dae304e2f9d885f77d2b17adab9e17e921b321eccd61c77"
            ];
            weight = weight
                // Initializes storage version (to 1)
                .saturating_add(migrations::migrate_to_v1_separate_emission::migrate_to_v1_separate_emission::<T>())
                // Storage version v1 -> v2
                .saturating_add(migrations::migrate_to_v2_fixed_total_stake::migrate_to_v2_fixed_total_stake::<T>())
                // Doesn't check storage version. TODO: Remove after upgrade
                .saturating_add(migrations::migrate_create_root_network::migrate_create_root_network::<T>())
                // Storage version v2 -> v3
                .saturating_add(migrations::migrate_transfer_ownership_to_foundation::migrate_transfer_ownership_to_foundation::<T>(
                    hex,
                ))
                // Storage version v3 -> v4
                .saturating_add(migrations::migrate_delete_subnet_21::migrate_delete_subnet_21::<T>())
                // Storage version v4 -> v5
                .saturating_add(migrations::migrate_delete_subnet_3::migrate_delete_subnet_3::<T>())
                // Populate OwnedHotkeys map for coldkey swap. Doesn't update storage vesion.
                // Storage version v6 -> v7
                .saturating_add(migrations::migrate_populate_owned_hotkeys::migrate_populate_owned::<T>())
                // Migrate Commit-Reval 2.0
                .saturating_add(migrations::migrate_commit_reveal_v2::migrate_commit_reveal_2::<T>())
                // Migrate to RAO
                .saturating_add(migrations::migrate_rao::migrate_rao::<T>())
				// Fix the IsNetworkMember map to be consistent with other storage maps
				.saturating_add(migrations::migrate_fix_is_network_member::migrate_fix_is_network_member::<T>())
				.saturating_add(migrations::migrate_subnet_volume::migrate_subnet_volume::<T>())
				// Set the min burn across all subnets to a new minimum
				.saturating_add(migrations::migrate_set_min_burn::migrate_set_min_burn::<T>())
				// Set the min difficulty across all subnets to a new minimum
				.saturating_add(migrations::migrate_set_min_difficulty::migrate_set_min_difficulty::<T>())
                // Remove Stake map entries
				.saturating_add(migrations::migrate_remove_stake_map::migrate_remove_stake_map::<T>())
                // Remove unused maps entries
				.saturating_add(migrations::migrate_remove_unused_maps_and_values::migrate_remove_unused_maps_and_values::<T>())
                // Set last emission block number for all existed subnets before start call feature applied
                .saturating_add(migrations::migrate_set_first_emission_block_number::migrate_set_first_emission_block_number::<T>())
                // Remove all zero value entries in TotalHotkeyAlpha
                .saturating_add(migrations::migrate_remove_zero_total_hotkey_alpha::migrate_remove_zero_total_hotkey_alpha::<T>())
                // Wipe existing items to prevent bad decoding for new type
                .saturating_add(migrations::migrate_upgrade_revealed_commitments::migrate_upgrade_revealed_commitments::<T>())
                // Set subtoken enabled for all existed subnets
                .saturating_add(migrations::migrate_set_subtoken_enabled::migrate_set_subtoken_enabled::<T>())
                // Remove all entries in TotalHotkeyColdkeyStakesThisInterval
                .saturating_add(migrations::migrate_remove_total_hotkey_coldkey_stakes_this_interval::migrate_remove_total_hotkey_coldkey_stakes_this_interval::<T>())
                // Wipe the deprecated RateLimit storage item in the commitments pallet
                .saturating_add(migrations::migrate_remove_commitments_rate_limit::migrate_remove_commitments_rate_limit::<T>())
                // Remove all entries in orphaned storage items
                .saturating_add(
                    migrations::migrate_orphaned_storage_items::migrate_orphaned_storage_items::<T>(
                    ),
                )
                // Reset bonds moving average
                .saturating_add(migrations::migrate_reset_bonds_moving_average::migrate_reset_bonds_moving_average::<T>())
                // Reset max burn
                .saturating_add(migrations::migrate_reset_max_burn::migrate_reset_max_burn::<T>())
                // Migrate ColdkeySwapScheduled structure to new format
                .saturating_add(migrations::migrate_coldkey_swap_scheduled::migrate_coldkey_swap_scheduled::<T>())
                // Fix the root subnet TAO storage value
                .saturating_add(migrations::migrate_fix_root_subnet_tao::migrate_fix_root_subnet_tao::<T>())
                // Fix the owner disable the registration
                .saturating_add(migrations::migrate_set_registration_enable::migrate_set_registration_enable::<T>())
                // Migrate subnet symbols to fix the shift after subnet 81
                .saturating_add(migrations::migrate_subnet_symbols::migrate_subnet_symbols::<T>())
                // Migrate CRV3 add commit_block
                .saturating_add(migrations::migrate_crv3_commits_add_block::migrate_crv3_commits_add_block::<T>())
                // Migrate Commit-Reveal Settings
                .saturating_add(migrations::migrate_commit_reveal_settings::migrate_commit_reveal_settings::<T>())
                //Migrate CRV3 to TimelockedCommits
                .saturating_add(migrations::migrate_crv3_v2_to_timelocked::migrate_crv3_v2_to_timelocked::<T>())
                // Migrate to fix root counters
                .saturating_add(migrations::migrate_fix_root_tao_and_alpha_in::migrate_fix_root_tao_and_alpha_in::<T>())
                // Migrate last block rate limiting storage items
                .saturating_add(migrations::migrate_rate_limiting_last_blocks::migrate_obsolete_rate_limiting_last_blocks_storage::<T>())
                // Re-encode rate limit keys after introducing OwnerHyperparamUpdate variant
                .saturating_add(migrations::migrate_rate_limit_keys::migrate_rate_limit_keys::<T>())
                // Remove AddStakeBurn entries from LastRateLimitedBlock
                .saturating_add(migrations::migrate_remove_add_stake_burn_rate_limit::migrate_remove_add_stake_burn_rate_limit::<T>())
                // Migrate remove network modality
                .saturating_add(migrations::migrate_remove_network_modality::migrate_remove_network_modality::<T>())
                // Migrate Immunity Period
                .saturating_add(migrations::migrate_network_immunity_period::migrate_network_immunity_period::<T>())
                // Migrate Subnet Limit
                .saturating_add(migrations::migrate_subnet_limit_to_default::migrate_subnet_limit_to_default::<T>())
                // Migrate Lock Reduction Interval
                .saturating_add(migrations::migrate_network_lock_reduction_interval::migrate_network_lock_reduction_interval::<T>())
                // Migrate subnet locked balances
                .saturating_add(migrations::migrate_subnet_locked::migrate_restore_subnet_locked::<T>())
                // Migrate subnet burn cost to 2500
                .saturating_add(migrations::migrate_network_lock_cost_2500::migrate_network_lock_cost_2500::<T>())
                // Cleanup child/parent keys
                .saturating_add(migrations::migrate_fix_childkeys::migrate_fix_childkeys::<T>())
                // Migrate AutoStakeDestinationColdkeys
                .saturating_add(migrations::migrate_auto_stake_destination::migrate_auto_stake_destination::<T>())
                // Migrate Kappa to default (0.5)
                .saturating_add(migrations::migrate_kappa_map_to_default::migrate_kappa_map_to_default::<T>())
                // Remove obsolete map entries
                .saturating_add(migrations::migrate_remove_tao_dividends::migrate_remove_tao_dividends::<T>())
                // Re-init tao flows
                .saturating_add(Self::start_flow())
                .saturating_add(migrations::migrate_init_tao_flow::migrate_init_tao_flow::<T>())
                // Migrate pending emissions
                .saturating_add(migrations::migrate_pending_emissions::migrate_pending_emissions::<T>())
                // Reset unactive subnets
                .saturating_add(migrations::migrate_reset_unactive_sn::migrate_reset_unactive_sn::<T>())
                // Remove old identity map entries(Identities, SubnetIdentities, SubnetIdentitiesV2)
                .saturating_add(migrations::migrate_remove_old_identity_maps::migrate_remove_old_identity_maps::<T>())
                // Remove unknown neuron axon, certificate prom
                .saturating_add(migrations::migrate_remove_unknown_neuron_axon_cert_prom::migrate_remove_unknown_neuron_axon_cert_prom::<T>())
                // Fix staking hot keys
                .saturating_add(migrations::migrate_fix_staking_hot_keys::migrate_fix_staking_hot_keys::<T>())
                // Migrate coldkey swap scheduled to announcements
                .saturating_add(migrations::migrate_coldkey_swap_scheduled_to_announcements::migrate_coldkey_swap_scheduled_to_announcements::<T>())
                // Migration for new Neuron Registration
                .saturating_add(migrations::migrate_clear_deprecated_registration_maps::migrate_clear_deprecated_registration_maps::<T>())
                // Migrate fix bad hk swap
                .saturating_add(migrations::migrate_fix_bad_hk_swap::migrate_fix_bad_hk_swap::<T>())
                // Fix RootClaimed overclaim caused by single-subnet hotkey swap bug
                .saturating_add(migrations::migrate_fix_root_claimed_overclaim::migrate_fix_root_claimed_overclaim::<T>())
                // Mint missing SubnetTAO and SubnetLocked into subnet accounts to make TotalIssuance match in balances and subtensor
                .saturating_add(migrations::migrate_subnet_balances::migrate_subnet_balances::<T>())
                // Fix testnet Subtensor TotalIssuance after the EVM fees issue.
                .saturating_add(migrations::migrate_fix_total_issuance_evm_fees::migrate_fix_total_issuance_evm_fees::<T>())
                // Freeze Balances↔Subtensor gap and enable burn/recycle counters (default Burn).
                .saturating_add(migrations::migrate_tao_removal_accounting::migrate_tao_removal_accounting::<T>())
                // Scale staker-yield EMA from whole bps to nano-bps (no upward deadzone).
                .saturating_add(migrations::migrate_staker_yield_ema_precision::migrate_staker_yield_ema_precision::<T>())
                // Remove deprecated conviction lock storage.
                .saturating_add(migrations::migrate_remove_deprecated_conviction_maps::migrate_remove_deprecated_conviction_maps::<T>())
                // Reset testnet conviction lock storage before deploying the current design.
                .saturating_add(migrations::migrate_reset_tnet_conviction_locks::migrate_reset_tnet_conviction_locks::<T>())
                // Seed LastEpochBlock for dynamic-tempo / owner-triggered-epochs feature
                .saturating_add(migrations::migrate_dynamic_tempo::migrate_dynamic_tempo::<T>())
                // Populate locking reverse map.
                .saturating_add(migrations::migrate_populate_locking_coldkeys::migrate_populate_locking_coldkeys::<T>())
                // Capture the runtime-upgrade block for TAO-in refund cutover.
                .saturating_add(migrations::migrate_tao_in_refund_deployment_block::migrate_tao_in_refund_deployment_block::<T>())
                // Fix lock state left behind by subnet-scoped hotkey swaps.
                .saturating_add(migrations::migrate_fix_subnet_hotkey_lock_swaps::migrate_fix_subnet_hotkey_lock_swaps::<T>())
                // Populate reverse lookup index for EVM address associations.
                .saturating_add(migrations::migrate_associated_evm_address_index::migrate_associated_evm_address_index::<T>())
                // Fold deprecated SubnetTaoProvided / SubnetAlphaInProvided residuals into the
                // main AMM reserves (issue #2793). Guarded by HasMigrationRun, so it only runs once.
                .saturating_add(migrations::migrate_cleanup_swap_v3::migrate_cleanup_swap_v3::<T>())
                // Remove orphan SubnetIdentitiesV3 entries left for recycled netuids.
                .saturating_add(migrations::migrate_clear_orphan_subnet_identities_v3::migrate_clear_orphan_subnet_identities_v3::<T>())
                // Backfill ColdkeyCollateralHotkeys from standing MinerCollateral rows.
                .saturating_add(migrations::migrate_coldkey_collateral_hotkeys::migrate_coldkey_collateral_hotkeys::<T>())
                // Backfill the O(1) aggregate used by the voting-power precompile.
                .saturating_add(migrations::migrate_total_voting_power::migrate_total_voting_power::<T>())
                // Backfill the per-subnet aggregate of all hotkey alpha stake.
                .saturating_add(migrations::migrate_total_alpha_staked::migrate_total_alpha_staked::<T>())
                // Kick off the unified beta-basket seed (cursor only — conversion is on_idle
                // so ORU stays idempotent for try-runtime). Fresh key so chains that ran the
                // superseded per-slot v1 seed still convert.
                .saturating_add(migrations::migrate_seed_beta_basket::kickoff_seed_beta_basket_v2::<T>())
                // Root admission: 1 reg/block, 2/interval, 7200-block immunity,
                // 1 TAO burn floor. Prune in `do_root_register` skips immune UIDs.
                .saturating_add(migrations::migrate_tune_root_registration::migrate_tune_root_registration::<T>())
                // Kill the stale quantile-derived emission gate bar so the
                // rank-32 bar (DefaultEmissionBarRank) applies from the first
                // recompute after the upgrade instead of the next cadence boundary.
                .saturating_add(migrations::migrate_reset_emission_gate_bar::migrate_reset_emission_gate_bar::<T>())
                // Repair stabilized SubnetAlphaOut undercounts caused by duplicated RAO-launch
                // local dividends and legacy root dividends omitted from the root counter.
                .saturating_add(migrations::migrate_fix_rao_alpha_out_accounting::migrate_fix_rao_alpha_out_accounting::<T>())
                // Remove prior-generation alpha-asset counter offsets from recycled mainnet
                // netuids without discarding burns accumulated by their current generations.
                .saturating_add(migrations::migrate_rebase_recycled_alpha_asset_counters::migrate_rebase_recycled_alpha_asset_counters::<T>())
                // Add pre-tracking burns to the generation-scoped AlphaBurned counters. This
                // follows both AlphaOut repair and recycled-generation counter rebasing.
                .saturating_add(migrations::migrate_backfill_historical_alpha_burned::migrate_backfill_historical_alpha_burned::<T>())
                // Rebuild every hotkey's lock aggregates from the individual locks and drop
                // the former owner aggregates.
                .saturating_add(migrations::migrate_one_lock_bucket_per_hotkey::migrate_one_lock_bucket_per_hotkey::<T>())
                // Drop the spender from gamma deposits and services; a deposit's hotkey spends it.
                .saturating_add(migrations::migrate_drop_gamma_spenders::migrate_drop_gamma_spenders::<T>())
                // Schedule the large storage-GC sweep. Actual work is bounded by the remaining
                // on_idle weight over subsequent blocks.
                .saturating_add(migrations::migrate_storage_bloat_v2::kickoff_storage_bloat_cleanup::<T>())
                // Schedule stale StakingHotkeys relationship cleanup. It runs after storage GC
                // and uses only otherwise-unused on_idle weight; normal operations stay enabled.
                .saturating_add(migrations::migrate_cleanup_staking_hotkeys::kickoff_staking_hotkeys_cleanup::<T>())
                // Start the measurement of the longest list of parents, which bounds what an
                // index hotkey reads. The lists are read in on_idle, a part in each block.
                .saturating_add(migrations::migrate_measure_longest_parent_keys::kickoff_measure_longest_parent_keys::<T>())
                // Copy the gamma that hotkeys spent at services into the totals by payer.
                .saturating_add(migrations::migrate_backfill_gamma_spent_by_payer::migrate_backfill_gamma_spent_by_payer::<T>());
            // The beta-baseline seed (`migrate_stamp_beta_baselines`), the root pot
            // reconciliation (`migrate_fix_root_pot_shortfall`), the TotalStake resync
            // (`migrate_resync_total_stake`, issue #3156), the share-pool reconciliation,
            // the subnet lifecycle backfill, and the root-weights removal
            // (`migrate_remove_root_weights`) run from the runtime `Migrations` tuple instead
            // of this hook, so try-runtime validates their pre/post-upgrade invariants against
            // real network state.
            weight
        }

        #[cfg(feature = "try-runtime")]
        fn try_state(_n: BlockNumberFor<T>) -> Result<(), sp_runtime::TryRuntimeError> {
            // Childkey dividend normalization still pays the original budget after recycling.
            // Read storage because AdminUtils::sudo_set_ck_burn can override the default.
            ensure!(
                CKBurn::<T>::get() == 0,
                "CKBurn is nonzero: childkey dividend payouts must conserve alpha before enabling burn"
            );
            // Disabled: https://github.com/RaoFoundation/subtensor/pull/1166
            // Self::check_total_stake()?;
            Self::check_parent_keys_bound()?;
            migrations::migrate_subnet_state::subnet_state::try_state::<T>()?;
            migrations::migrate_resync_basket_sell_cap_v3::try_state::<T>()?;
            migrations::migrate_reconcile_alpha_accounting::try_state::<T>()?;
            migrations::migrate_tao_removal_accounting::try_state::<T>()?;
            migrations::migrate_staker_yield_ema_precision::try_state::<T>()
        }

        fn on_idle(_block: BlockNumberFor<T>, limit: Weight) -> Weight {
            let status_weight = T::DbWeight::get().reads(2);
            let alpha_in_progress = migrations::migrate_alpha_v2::in_progress::<T>();
            let seed_in_progress =
                migrations::migrate_seed_beta_basket::seed_beta_basket_v2_in_progress::<T>();

            // Dissolution removes RootClaimable/RootClaimed state that the seed still needs.
            // Give the migration exclusive ownership of those legacy maps until it completes;
            // queued dissolutions resume on the first subsequent idle block. Alpha conversion
            // also retains ownership of positions until its accounting sweep finishes.
            let mut weight = if seed_in_progress || alpha_in_progress {
                status_weight
            } else {
                Self::remove_data_for_dissolved_networks(limit.saturating_sub(status_weight))
                    .saturating_add(status_weight)
            };

            if weight.all_lt(limit) {
                weight.saturating_accrue(Self::process_network_registration_queue());
            }

            if weight.all_lt(limit) {
                let mut meter = WeightMeter::with_limit(limit.saturating_sub(weight));
                Self::drain_mech_weight_delegate_lifecycle(&mut meter);
                weight.saturating_accrue(meter.consumed());
            }

            // Parents whose stake just changed: re-check the childkey threshold here, metered,
            // instead of inside the stake extrinsics, and suspend or resume their relations.
            if weight.all_lt(limit) {
                weight.saturating_accrue(Self::process_childkey_threshold_checks(
                    limit.saturating_sub(weight),
                ));
            }

            // Measure the lists of parents for the index hotkeys, until all are measured. No
            // index opens before that.
            if weight.all_lt(limit) {
                weight.saturating_accrue(
                    migrations::migrate_measure_longest_parent_keys::continue_measure_longest_parent_keys::<T>(
                        limit.saturating_sub(weight),
                    ),
                );
            }

            // Give one index hotkey its turn to take the children its rule picks now.
            if weight.all_lt(limit) {
                weight.saturating_accrue(Self::process_index_refresh(limit.saturating_sub(weight)));
            }

            // Continue the multi-block beta-basket seed migration until HasMigrationRun is set.
            // Always call it while the cursor exists: its adaptive limits normally respect the
            // remaining weight, but it deliberately performs one overweight item when needed
            // so an individually oversized row/hotkey cannot stall the migration forever.
            if seed_in_progress {
                weight.saturating_accrue(
                    migrations::migrate_seed_beta_basket::migrate_seed_beta_basket_v2_with_limit::<
                        T,
                    >(limit.saturating_sub(weight)),
                );
            }

            // Storage GC is independent from beta-basket conversion, but both are large. Let the
            // state-sensitive seed finish first and then consume only otherwise-unused block
            // weight, so normal extrinsics and dissolution work retain priority.
            if weight.all_lt(limit) {
                weight.saturating_accrue(
                    migrations::migrate_total_alpha_staked::continue_total_alpha_staked::<T>(
                        limit.saturating_sub(weight),
                    ),
                );
            }

            if !seed_in_progress && alpha_in_progress && weight.all_lt(limit) {
                weight.saturating_accrue(migrations::migrate_alpha_v2::continue_migration::<T>(
                    limit.saturating_sub(weight),
                ));
            }

            if !seed_in_progress && !alpha_in_progress && weight.all_lt(limit) {
                weight.saturating_accrue(
                    migrations::migrate_storage_bloat_v2::continue_storage_bloat_cleanup::<T>(
                        limit.saturating_sub(weight),
                    ),
                );
            }

            // StakingHotkeys cleanup depends on storage GC having completed all of its targets.
            // Gate on the positive completion marker rather than cursor absence so an absent or
            // unexpectedly removed cursor cannot start the dependent cleanup early.
            let storage_bloat_completion_read = T::DbWeight::get().reads(1);
            let storage_bloat_complete = if !seed_in_progress
                && !alpha_in_progress
                && weight
                    .saturating_add(storage_bloat_completion_read)
                    .all_lt(limit)
            {
                weight.saturating_accrue(storage_bloat_completion_read);
                migrations::migrate_storage_bloat_v2::storage_bloat_cleanup_complete::<T>()
            } else {
                false
            };
            if !seed_in_progress && storage_bloat_complete && weight.all_lt(limit) {
                weight.saturating_accrue(
                    migrations::migrate_cleanup_staking_hotkeys::continue_staking_hotkeys_cleanup::<
                        T,
                    >(limit.saturating_sub(weight)),
                );
            }

            // Repair historical omissions only after conversion and destructive
            // index cleanup finish. Normal deposits maintain their own associations.
            let repair_status = T::DbWeight::get().reads(1);
            if !seed_in_progress
                && !alpha_in_progress
                && storage_bloat_complete
                && weight.saturating_add(repair_status).all_lte(limit)
            {
                let cleanup_done = HasMigrationRun::<T>::get(
                    migrations::migrate_cleanup_staking_hotkeys::MIGRATION_NAME,
                );
                weight.saturating_accrue(repair_status);
                if cleanup_done {
                    weight.saturating_accrue(
                        migrations::migrate_restore_staking_hotkeys::continue_restore::<T>(
                            limit.saturating_sub(weight),
                        ),
                    );
                }
            }

            weight
        }
    }

    impl<T: Config> Pallet<T> {
        // This function is to clean up the old hotkey swap records
        // It just clean up for one subnet at a time, according to the block number
        #[cfg(test)]
        pub(crate) fn clean_up_hotkey_swap_records(block_number: BlockNumberFor<T>) -> Weight {
            Self::clean_up_hotkey_swap_records_for(block_number, &Self::get_all_subnet_netuids())
        }

        fn clean_up_hotkey_swap_records_for(
            block_number: BlockNumberFor<T>,
            netuids: &[NetUid],
        ) -> Weight {
            let mut weight = Weight::from_parts(0, 0);
            let hotkey_swap_on_subnet_interval = T::HotkeySwapOnSubnetInterval::get();
            let block_number: u64 = TryInto::try_into(block_number)
                .ok()
                .expect("blockchain will not exceed 2^64 blocks; QED.");
            weight.saturating_accrue(T::DbWeight::get().reads(2_u64));
            weight.saturating_accrue(T::DbWeight::get().reads(netuids.len() as u64));

            if let Some(slot) = block_number.checked_rem(hotkey_swap_on_subnet_interval) {
                // only handle the subnet with the same residue as current block number by HotkeySwapOnSubnetInterval
                for netuid in netuids.iter().filter(|netuid| {
                    (u16::from(**netuid) as u64).checked_rem(hotkey_swap_on_subnet_interval)
                        == Some(slot)
                }) {
                    // Iterate over all the coldkeys in the subnet
                    for (coldkey, swap_block_number) in
                        LastHotkeySwapOnNetuid::<T>::iter_prefix(netuid)
                    {
                        // Clean up out of date swap records
                        if swap_block_number.saturating_add(hotkey_swap_on_subnet_interval)
                            < block_number
                        {
                            LastHotkeySwapOnNetuid::<T>::remove(netuid, coldkey);
                            weight.saturating_accrue(T::DbWeight::get().writes(1_u64));
                        }
                        weight.saturating_accrue(T::DbWeight::get().reads(1_u64));
                    }
                    for (hotkey, cooldown_until) in StakeMoveCooldownUntil::<T>::iter_prefix(netuid)
                    {
                        if cooldown_until <= block_number {
                            StakeMoveCooldownUntil::<T>::remove(netuid, hotkey);
                            weight.saturating_accrue(T::DbWeight::get().writes(1_u64));
                        }
                        weight.saturating_accrue(T::DbWeight::get().reads(1_u64));
                    }
                }
            }
            weight
        }
    }
}
