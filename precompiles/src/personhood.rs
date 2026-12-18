use core::marker::PhantomData;

use pallet_evm::PrecompileHandle;
use precompile_utils::EvmResult;
use sp_core::H256;

use crate::{PrecompileExt, PrecompileHandleExt};

pub struct PersonhoodPrecompile<R>(PhantomData<R>);

impl<R> PrecompileExt<R::AccountId> for PersonhoodPrecompile<R>
where
    R: frame_system::Config + pallet_evm::Config + pallet_personhood::Config,
    R::AccountId: From<[u8; 32]>,
{
    // Index 2069 is claimed by open PR #3373; 2070 avoids a permanent index collision.
    const INDEX: u64 = 2070;
}

#[precompile_utils::precompile]
impl<R> PersonhoodPrecompile<R>
where
    R: frame_system::Config + pallet_evm::Config + pallet_personhood::Config,
    R::AccountId: From<[u8; 32]>,
{
    /// Returns `(valid, personId, expiresAt)` for `(attester, coldkey)`.
    /// `personId == bytes32(0)` indicates no row exists; `expiresAt == 0` indicates no expiry.
    #[precompile::public("getAttestation(bytes32,bytes32)")]
    #[precompile::view]
    fn get_attestation(
        handle: &mut impl PrecompileHandle,
        attester: H256,
        coldkey: H256,
    ) -> EvmResult<(bool, H256, u64)> {
        // Attestations + System::Number reads
        handle.record_db_reads::<R>(2)?;
        Ok(
            match pallet_personhood::Pallet::<R>::get_attestation_status(
                &R::AccountId::from(attester.0),
                &R::AccountId::from(coldkey.0),
            ) {
                Some((valid, person_id, expires_at)) => {
                    (valid, H256::from(person_id), expires_at.unwrap_or(0))
                }
                None => (false, H256::zero(), 0),
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::{
        AccountId, Balances, Personhood, Runtime, RuntimeOrigin, System, addr_from_index,
        new_test_ext, precompiles, selector_u32,
    };
    use frame_support::{assert_ok, traits::Currency};
    use precompile_utils::{
        prelude::RuntimeHelper,
        solidity::{encode_return_value, encode_with_selector},
        testing::PrecompileTesterExt,
    };
    use subtensor_runtime_common::TaoBalance;

    #[test]
    fn get_attestation_handles_absent_active_and_expired_rows() {
        new_test_ext().execute_with(|| {
            assert_eq!(PersonhoodPrecompile::<Runtime>::INDEX, 2070);
            System::set_block_number(10);

            let attester_bytes = [1u8; 32];
            let coldkey_bytes = [2u8; 32];
            let person_id = [9u8; 32];
            let attester = AccountId::from(attester_bytes);
            let coldkey = AccountId::from(coldkey_bytes);
            let _ = Balances::deposit_creating(&attester, TaoBalance::new(100_000_000));

            let precompiles = precompiles::<PersonhoodPrecompile<Runtime>>();
            let caller = addr_from_index(1);
            let address = addr_from_index(2070);
            let expected_gas = RuntimeHelper::<Runtime>::db_read_gas_cost().saturating_mul(2);
            let input = encode_with_selector(
                selector_u32("getAttestation(bytes32,bytes32)"),
                (H256::from(attester_bytes), H256::from(coldkey_bytes)),
            );

            // Absent row returns (false, 0x00..00, 0), including under STATICCALL.
            precompiles
                .prepare_test(caller, address, input.clone())
                .with_static_call(true)
                .expect_cost(expected_gas)
                .execute_returns_raw(encode_return_value((false, H256::zero(), 0u64)));

            // View precompile rejects attached value.
            precompiles
                .prepare_test(caller, address, input.clone())
                .with_value(1)
                .execute_reverts(|err| err == b"Function is not payable");

            // Active row with expiry at block 20.
            assert_ok!(Personhood::attest(
                RuntimeOrigin::signed(attester.clone()),
                coldkey.clone(),
                person_id,
                Some(20),
            ));
            precompiles
                .prepare_test(caller, address, input.clone())
                .with_static_call(true)
                .expect_cost(expected_gas)
                .execute_returns_raw(encode_return_value((true, H256::from(person_id), 20u64)));

            // Inclusive expiry at block 20.
            System::set_block_number(20);
            precompiles
                .prepare_test(caller, address, input.clone())
                .with_static_call(true)
                .expect_cost(expected_gas)
                .execute_returns_raw(encode_return_value((true, H256::from(person_id), 20u64)));

            // Expired at block 21: valid = false while preserving stored personId & expiresAt.
            System::set_block_number(21);
            precompiles
                .prepare_test(caller, address, input.clone())
                .with_static_call(true)
                .expect_cost(expected_gas)
                .execute_returns_raw(encode_return_value((false, H256::from(person_id), 20u64)));

            // Unlink clears row back to absent.
            assert_ok!(Personhood::unlink(RuntimeOrigin::signed(coldkey), attester,));
            precompiles
                .prepare_test(caller, address, input)
                .with_static_call(true)
                .expect_cost(expected_gas)
                .execute_returns_raw(encode_return_value((false, H256::zero(), 0u64)));
        });
    }
}
