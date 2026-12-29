//! Extrinsics whose transaction fee is charged to the signing hotkey's owning
//! coldkey instead of the hotkey itself. Every entry resolves its signed origin as
//! a hotkey; the coldkey is charged only when that hotkey has an owner, otherwise
//! the signer pays (see [`ColdkeyFeeCallFilter`]). Extend one line per extrinsic as
//! more hotkey-origin calls are opted in.

use crate::transaction_payment_wrapper::ColdkeyFeeCallFilter;
use crate::{Runtime, RuntimeCall};
use frame_support::traits::Contains;
use pallet_commitments::Call as CommitmentsCall;
use pallet_subtensor::Call as SubtensorCall;
use subtensor_macros::call_filter_group;

call_filter_group!(
    ColdkeyPaysFeeCalls,
    [
        RuntimeCall::SubtensorModule(SubtensorCall::set_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::set_mechanism_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::batch_set_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::commit_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::commit_mechanism_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::batch_commit_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::commit_crv3_mechanism_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::commit_timelocked_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::commit_timelocked_mechanism_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::reveal_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::reveal_mechanism_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::batch_reveal_weights),
        RuntimeCall::SubtensorModule(SubtensorCall::serve_axon),
        RuntimeCall::SubtensorModule(SubtensorCall::serve_axon_tls),
        RuntimeCall::SubtensorModule(SubtensorCall::serve_prometheus),
        RuntimeCall::SubtensorModule(SubtensorCall::associate_evm_key),
        RuntimeCall::Commitments(CommitmentsCall::set_commitment),
    ]
);

impl ColdkeyFeeCallFilter<RuntimeCall> for Runtime {
    fn charges_coldkey(call: &RuntimeCall) -> bool {
        // Every call in `ColdkeyPaysFeeCalls` is `Pays::No`, so a deposit guard is never
        // stripped for it; match `call` directly.
        ColdkeyPaysFeeCalls::contains(call)
    }

    fn unwrap_deposit_guard(call: &RuntimeCall) -> &RuntimeCall {
        use frame_support::dispatch::{GetDispatchInfo, Pays};

        let unwrapped = crate::hashed_extrinsic::unwrap_deposit_guarded_call(call);
        // Never strip a deposit guard for fee sponsorship when the inner call is `Pays::No`:
        // `batch_all` flips `pays_fee` to `Pays::Yes`, bypassing fee-free call guards
        // (`CheckWeights`/`CheckRateLimits`) and billing unbounded failed weight onto the
        // coldkey or `real` account.
        if !core::ptr::eq(unwrapped, call) && unwrapped.get_dispatch_info().pays_fee == Pays::No {
            return call;
        }
        unwrapped
    }
}
