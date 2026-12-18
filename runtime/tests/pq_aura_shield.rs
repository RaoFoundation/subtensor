use codec::Encode;
use frame_support::{assert_ok, traits::Hooks};
use node_subtensor_runtime::{
    Aura, BuildStorage, MevShield, Runtime, RuntimeGenesisConfig, RuntimeOrigin, System,
};
use sp_consensus_aura::AURA_ENGINE_ID;
use sp_runtime::{Digest, DigestItem};
use stp_shield::{MLKEM768_ENC_KEY_LEN, ShieldEncKey};
use subtensor_pq_consensus::{ConsensusSchemeId, PqAuthorityId};

#[test]
#[allow(clippy::unwrap_used)]
fn clients_resume_shielding_after_rotated_aura_author_announces() {
    let mut ext: sp_io::TestExternalities = RuntimeGenesisConfig::default()
        .build_storage()
        .unwrap()
        .into();
    ext.execute_with(|| {
        let classical = PqAuthorityId::Legacy([1; 32]);
        let pq = PqAuthorityId::new(ConsensusSchemeId::SlhDsaShake128s, vec![2; 32]).unwrap();
        Aura::change_authorities(vec![classical.clone()].try_into().unwrap());
        assert!(Aura::schedule_authorities_change(
            4.into(),
            vec![pq.clone()].try_into().unwrap()
        ));
        let old_key: ShieldEncKey = vec![3; MLKEM768_ENC_KEY_LEN].try_into().unwrap();
        let new_key: ShieldEncKey = vec![4; MLKEM768_ENC_KEY_LEN].try_into().unwrap();
        pallet_shield::AuthorKeys::<Runtime>::insert(&classical, &old_key);
        for slot in 1u32..=5 {
            let digest = Digest {
                logs: vec![DigestItem::PreRuntime(
                    AURA_ENGINE_ID,
                    u64::from(slot).encode(),
                )],
            };
            System::initialize(&slot, &Default::default(), &digest);
            Aura::on_initialize(slot);
            let announced = if slot < 4 { &old_key } else { &new_key };
            assert_ok!(MevShield::announce_next_key(
                RuntimeOrigin::none(),
                Some(announced.clone())
            ));
            let expected = match slot {
                1 => Some(&old_key),
                5 => Some(&new_key),
                _ => None,
            };
            assert_eq!(pallet_shield::NextKey::<Runtime>::get().as_ref(), expected);
            System::finalize();
        }
        assert_eq!(pallet_shield::AuthorKeys::<Runtime>::get(pq), Some(new_key));
    });
}
