//! Shared post-quantum and derived records; existing storage encodings are unchanged.
use super::*;
use alloc::vec::Vec;
use frame_support::{
    BoundedVec, ensure,
    pallet_prelude::Zero,
    traits::{ConstU32, Get},
    transactional,
    weights::Weight,
};
use sp_runtime::DispatchError;

pub const MAX_DERIVED_DEPTH: u8 = 16;
pub const MAX_DERIVED_NODES: u32 = 1024;
pub type DerivedSignatories = BoundedVec<AccountId32, ConstU32<100>>;
pub type EncodedProxyType = BoundedVec<u8, ConstU32<32>>;

#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct MlDsaAccountRecord {
    pub descriptor: subtensor_hashed::mldsa::Descriptor,
    pub generation: u64,
    pub commitment: [u8; 64],
}

/// The runtime verifier authenticates the complete transcript before passing
/// this ticket through normal transaction validation and preparation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidatedMlDsaProof {
    account: AccountId32,
    profile: u8,
    generation: u64,
    commitment: [u8; 64],
    next_commitment: [u8; 64],
    auto_register_descriptor: Option<subtensor_hashed::mldsa::Descriptor>,
}

impl ValidatedMlDsaProof {
    /// True when this generation-0 proof will auto-register an off-curve rotating
    /// ML-DSA or Falcon account atomically during transaction preparation.
    pub fn is_auto_register(&self) -> bool {
        self.auto_register_descriptor.is_some()
    }
}

#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub enum AuthenticationKind {
    Ordinary,
    HashedV1,
    MlDsa,
    DerivedPq,
}

#[derive(
    Clone,
    Copy,
    Debug,
    PartialEq,
    Eq,
    Encode,
    Decode,
    DecodeWithMemTracking,
    TypeInfo,
    MaxEncodedLen,
)]
pub enum SecurityFloor {
    Unrestricted,
    Committed,
    PqRequired,
}

/// Fixed to Subtensor's existing u32 block-height derivation and SCALE-encoded
/// proxy type. The runtime hook must decode/re-encode proxy_type canonically.
#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub enum DerivedDescriptor {
    Multisig {
        threshold: u16,
        signatories: DerivedSignatories,
    },
    Derivative {
        parent: AccountId32,
        index: u16,
    },
    PureProxy {
        spawner: AccountId32,
        proxy_type: EncodedProxyType,
        index: u16,
        height: u32,
        extrinsic_index: u32,
    },
}

impl DerivedDescriptor {
    /// Existing FRAME account derivation bytes, not a new identity namespace.
    pub fn account_id(&self) -> AccountId32 {
        let hash = match self {
            Self::Multisig {
                threshold,
                signatories,
            } => (b"modlpy/utilisuba", signatories.as_slice(), threshold)
                .using_encoded(sp_io::hashing::blake2_256),
            Self::Derivative { parent, index } => {
                (b"modlpy/utilisuba", parent, index).using_encoded(sp_io::hashing::blake2_256)
            }
            Self::PureProxy {
                spawner,
                proxy_type,
                index,
                height,
                extrinsic_index,
            } => {
                let mut bytes = (b"modlpy/proxy____", spawner, height, extrinsic_index).encode();
                bytes.extend_from_slice(proxy_type);
                index.encode_to(&mut bytes);
                sp_io::hashing::blake2_256(&bytes)
            }
        };
        AccountId32::new(hash)
    }
}

#[derive(
    Clone, Debug, PartialEq, Eq, Encode, Decode, DecodeWithMemTracking, TypeInfo, MaxEncodedLen,
)]
pub struct DerivedAuthorityRecord {
    pub descriptor: DerivedDescriptor,
    /// Freeze the already-protected members sufficient to intersect every
    /// quorum. Later protection of a weak member cannot expand this proof.
    pub pq_dependencies: DerivedSignatories,
    /// Depth and expanded node count are cached only for immutable dependencies
    /// with permanent PqRequired floors. Shared nodes are counted repeatedly.
    pub depth: u8,
    pub nodes: u32,
}

impl<T: Config> Pallet<T> {
    /// V1 registration retains its historical meaning; security checks should
    /// use this unified query instead of querying Accounts directly.
    pub fn authentication_kind(account: &AccountId32) -> AuthenticationKind {
        if Accounts::<T>::contains_key(account) {
            AuthenticationKind::HashedV1
        } else if MlDsaAccounts::<T>::contains_key(account) {
            AuthenticationKind::MlDsa
        } else if DerivedAuthorities::<T>::contains_key(account) {
            AuthenticationKind::DerivedPq
        } else {
            AuthenticationKind::Ordinary
        }
    }

    pub fn is_protected(account: &AccountId32) -> bool {
        Self::authentication_kind(account) != AuthenticationKind::Ordinary
    }

    pub fn is_registered_mldsa(account: &AccountId32) -> bool {
        MlDsaAccounts::<T>::contains_key(account)
    }

    pub fn is_stateless_pq_authority(account: &AccountId32) -> bool {
        StatelessPqAuthorities::<T>::contains_key(account)
    }

    pub fn authority_meets(account: &AccountId32, floor: SecurityFloor) -> bool {
        use frame_support::traits::Contains;
        match floor {
            SecurityFloor::Unrestricted => true,
            SecurityFloor::Committed => {
                Self::is_protected(account)
                    || StatelessPqAuthorities::<T>::contains_key(account)
                    || T::ExternalPqAuthority::is_committed(account)
            }
            SecurityFloor::PqRequired => {
                VerifiedDerivedPq::<T>::contains_key(account)
                    || MlDsaAccounts::<T>::contains_key(account)
                    || StatelessPqAuthorities::<T>::contains_key(account)
                    || T::ExternalPqAuthority::contains(account)
            }
        }
    }

    /// Called by the depth-ordered upgrade or explicit idempotent registration.
    /// Only direct, already verified dependencies count toward the old quorum.
    pub(crate) fn verify_legacy_quorum(record: &DerivedAuthorityRecord) -> bool {
        if record.depth == 0 || record.depth > MAX_DERIVED_DEPTH || record.nodes > MAX_DERIVED_NODES
        {
            return false;
        }
        let required = match &record.descriptor {
            // More than n - threshold members must be PQ to intersect every quorum.
            DerivedDescriptor::Multisig {
                threshold,
                signatories,
            } => signatories
                .len()
                .saturating_sub(usize::from(*threshold))
                .saturating_add(1),
            DerivedDescriptor::Derivative { .. } | DerivedDescriptor::PureProxy { .. } => 1,
        };
        record
            .pq_dependencies
            .iter()
            .filter(|dep| Self::authority_meets(dep, SecurityFloor::PqRequired))
            .take(required)
            .count()
            == required
    }

    /// True if the parent's `AuthenticationKind` (`MlDsa`/`DerivedPq`) or external permanent PQ
    /// binding requires protected derived accounts rather than legacy `as_derivative`/`create_pure`.
    /// Stateless fixed PQ keys retain permission for both unprotected and protected children.
    pub fn requires_pq_derived_protection(account: &AccountId32) -> bool {
        use frame_support::traits::Contains;
        matches!(
            Self::authentication_kind(account),
            AuthenticationKind::MlDsa | AuthenticationKind::DerivedPq
        ) || T::ExternalPqAuthority::contains(account)
    }

    /// True if `account` has PQ protection (`MlDsa`/`DerivedPq`/`StatelessPqAuthorities`/external
    /// PQ binding) or is currently authenticated as an off-curve stateless fixed PQ signer in the
    /// active extrinsic.
    pub fn is_known_pq_parent(account: &AccountId32) -> bool {
        Self::authority_meets(account, SecurityFloor::PqRequired)
            || (T::OnRegister::is_stateless_pq_signer(account)
                && subtensor_hashed::mldsa::rejects_legacy_public_keys(account.as_ref()))
    }

    /// Worst-case cost of one unified identity query. Callers must also budget
    /// proof sizes of the relevant records in their measured WeightInfo.
    pub fn protected_query_weight() -> Weight {
        T::DbWeight::get().reads(5)
    }

    pub(crate) fn check_new_kind(account: &AccountId32) -> DispatchResult {
        ensure!(
            !Self::is_protected(account) && !StatelessPqAuthorities::<T>::contains_key(account),
            Error::<T>::AuthenticationKindConflict
        );
        let alias = Self::evm_alias(account);
        ensure!(
            EvmAliases::<T>::get(alias).is_none_or(|existing| &existing == account),
            Error::<T>::AliasCollision
        );
        Ok(())
    }

    fn retain_account_and_alias(account: &AccountId32) {
        frame_system::Pallet::<T>::inc_providers(account);
        if frame_system::Pallet::<T>::account_nonce(account) == Default::default() {
            frame_system::Pallet::<T>::inc_account_nonce(account);
        }
        EvmAliases::<T>::insert(Self::evm_alias(account), account);
    }

    pub(crate) fn do_register_mldsa(
        sponsor: &AccountId32,
        descriptor: subtensor_hashed::mldsa::Descriptor,
    ) -> DispatchResult {
        ensure!(T::Enabled::get(), Error::<T>::Disabled);
        let account = AccountId32::new(subtensor_hashed::mldsa::account_id(&descriptor));
        let off_curve_fixed = descriptor.is_stateless()
            && subtensor_hashed::mldsa::rejects_legacy_public_keys(account.as_ref());
        ensure!(
            descriptor.is_supported() && !off_curve_fixed,
            Error::<T>::UnsupportedDescriptor
        );
        if let Some(record) = MlDsaAccounts::<T>::get(&account) {
            ensure!(
                record.descriptor == descriptor,
                Error::<T>::DescriptorMismatch
            );
            return Ok(());
        }
        Self::check_new_kind(&account)?;
        T::OnRegister::on_register_mldsa(&account, sponsor, &descriptor)?;
        let deposit = HashedAccountRegistrationDeposit::<T>::get();
        T::Currency::reserve(sponsor, deposit)?;
        Self::retain_account_and_alias(&account);
        MlDsaAccounts::<T>::insert(
            &account,
            MlDsaAccountRecord {
                descriptor,
                generation: 0,
                commitment: descriptor.initial_commitment,
            },
        );
        RegistrationSponsor::<T>::insert(&account, sponsor);
        Self::deposit_event(Event::RegisteredMlDsa {
            account,
            sponsor: sponsor.clone(),
            deposit,
        });
        Ok(())
    }

    /// A dependency's cached policy cannot change: direct ML-DSA records and external
    /// permanent PQ bindings may never revert to classical, and protected derived records
    /// are immutable.
    fn dependency(account: &AccountId32) -> Result<Option<(u8, u32)>, DispatchError> {
        use frame_support::traits::Contains;
        if MlDsaAccounts::<T>::contains_key(account)
            || StatelessPqAuthorities::<T>::contains_key(account)
            || T::ExternalPqAuthority::contains(account)
            || (T::OnRegister::is_stateless_pq_signer(account)
                && subtensor_hashed::mldsa::rejects_legacy_public_keys(account.as_ref()))
        {
            return Ok(Some((0, 1)));
        }
        if let Some(record) = DerivedAuthorities::<T>::get(account) {
            ensure!(
                record.depth <= MAX_DERIVED_DEPTH && record.nodes <= MAX_DERIVED_NODES,
                Error::<T>::DerivedAuthorityTooComplex
            );
            return Ok(Self::authority_meets(account, SecurityFloor::PqRequired)
                .then_some((record.depth, record.nodes)));
        }
        Ok(None)
    }

    fn derived_shape(
        descriptor: &DerivedDescriptor,
    ) -> Result<(u8, u32, DerivedSignatories), DispatchError> {
        let (members, threshold): (Vec<&AccountId32>, usize) = match descriptor {
            DerivedDescriptor::Multisig {
                threshold,
                signatories,
            } => {
                ensure!(
                    signatories.len() >= 2
                        && *threshold > 0
                        && usize::from(*threshold) <= signatories.len()
                        && signatories
                            .iter()
                            .zip(signatories.iter().skip(1))
                            .all(|(left, right)| left < right),
                    Error::<T>::InvalidDerivedAuthority
                );
                (signatories.iter().collect(), usize::from(*threshold))
            }
            DerivedDescriptor::Derivative { parent, .. } => (alloc::vec![parent], 1),
            DerivedDescriptor::PureProxy {
                spawner,
                proxy_type,
                ..
            } => {
                ensure!(!proxy_type.is_empty(), Error::<T>::InvalidDerivedAuthority);
                (alloc::vec![spawner], 1)
            }
        };
        let mut weak = 0usize;
        let mut depth = 0u8;
        let mut nodes = 1u32;
        let mut pq_dependencies = DerivedSignatories::default();
        for member in members {
            if let Some((child_depth, child_nodes)) = Self::dependency(member)? {
                pq_dependencies
                    .try_push(member.clone())
                    .map_err(|_| Error::<T>::DerivedAuthorityTooComplex)?;
                depth = depth.max(child_depth);
                nodes = nodes
                    .checked_add(child_nodes)
                    .ok_or(Error::<T>::DerivedAuthorityTooComplex)?;
            } else {
                weak = weak.saturating_add(1);
                nodes = nodes
                    .checked_add(1)
                    .ok_or(Error::<T>::DerivedAuthorityTooComplex)?;
            }
        }
        ensure!(threshold > weak, Error::<T>::InvalidDerivedAuthority);
        depth = depth
            .checked_add(1)
            .ok_or(Error::<T>::DerivedAuthorityTooComplex)?;
        ensure!(
            depth <= MAX_DERIVED_DEPTH && nodes <= MAX_DERIVED_NODES,
            Error::<T>::DerivedAuthorityTooComplex
        );
        Ok((depth, nodes, pq_dependencies))
    }

    /// Traverse only the frozen sufficient PQ proof. Optional membership edges
    /// may later gain protection, but cannot expand or establish this proof.
    fn ensure_acyclic(
        account: &AccountId32,
        pq_dependencies: &DerivedSignatories,
    ) -> DispatchResult {
        let mut pending: Vec<(AccountId32, u8)> = pq_dependencies
            .iter()
            .map(|member| (member.clone(), 1))
            .collect();
        let mut visited = alloc::collections::btree_set::BTreeSet::new();
        let mut traversed = 0u32;
        while let Some((member, depth)) = pending.pop() {
            ensure!(&member != account, Error::<T>::InvalidDerivedAuthority);
            ensure!(
                depth <= MAX_DERIVED_DEPTH,
                Error::<T>::DerivedAuthorityTooComplex
            );
            traversed = traversed
                .checked_add(1)
                .ok_or(Error::<T>::DerivedAuthorityTooComplex)?;
            ensure!(
                traversed <= MAX_DERIVED_NODES,
                Error::<T>::DerivedAuthorityTooComplex
            );
            if !visited.insert(member.clone()) {
                continue;
            }
            if let Some(record) = DerivedAuthorities::<T>::get(&member) {
                let next = depth
                    .checked_add(1)
                    .ok_or(Error::<T>::DerivedAuthorityTooComplex)?;
                pending.extend(
                    record
                        .pq_dependencies
                        .iter()
                        .map(|child| (child.clone(), next)),
                );
            }
        }
        Ok(())
    }

    /// Entry point for runtime creation hooks as well as the dispatchable. The
    /// runtime registration hook still validates provenance and current grants.
    #[transactional]
    pub fn register_derived_with_sponsor(
        sponsor: &AccountId32,
        descriptor: DerivedDescriptor,
    ) -> DispatchResult {
        Self::register_derived_with_authorization(sponsor, sponsor, descriptor)
    }

    /// Registration authority and deposit consent are independent. Runtime
    /// hooks must authenticate both; a sponsor never substitutes for the owner.
    pub fn register_derived_with_authorization(
        owner: &AccountId32,
        deposit_payer: &AccountId32,
        descriptor: DerivedDescriptor,
    ) -> DispatchResult {
        Self::register_derived_with_authorization_with_mode(
            owner,
            deposit_payer,
            descriptor,
            SudoOverrideMode::None,
        )
    }

    /// Same as [`Self::register_derived_with_authorization`], optionally permitting an active
    /// full Sudo call (`SudoOverrideMode::Full`) to bootstrap a freshly derived Sudo child while
    /// `T::Enabled` is `false` or while the parent is unfunded.
    #[transactional]
    pub fn register_derived_with_authorization_with_mode(
        owner: &AccountId32,
        deposit_payer: &AccountId32,
        descriptor: DerivedDescriptor,
        mode: SudoOverrideMode,
    ) -> DispatchResult {
        use frame_support::traits::Contains;
        let full_override = mode.is_full();
        ensure!(full_override || T::Enabled::get(), Error::<T>::Disabled);
        let account = descriptor.account_id();
        if let Some(record) = DerivedAuthorities::<T>::get(&account) {
            ensure!(
                record.descriptor == descriptor,
                Error::<T>::DescriptorMismatch
            );
            // After a P384 dependency migrates, an explicit replay of the
            // existing registration can restore its marker without a deposit.
            if !VerifiedDerivedPq::<T>::contains_key(&account)
                && Self::verify_legacy_quorum(&record)
            {
                VerifiedDerivedPq::<T>::insert(&account, ());
            }
            return Ok(());
        }
        Self::check_new_kind(&account)?;
        let (depth, nodes, pq_dependencies) = Self::derived_shape(&descriptor)?;
        Self::ensure_acyclic(&account, &pq_dependencies)?;
        if deposit_payer != owner {
            T::OnRegister::on_sponsored_deposit(&account, deposit_payer, &descriptor)?;
        }
        for dep in &pq_dependencies {
            if !MlDsaAccounts::<T>::contains_key(dep)
                && !DerivedAuthorities::<T>::contains_key(dep)
                && !StatelessPqAuthorities::<T>::contains_key(dep)
                && !T::ExternalPqAuthority::contains(dep)
            {
                ensure!(
                    subtensor_hashed::mldsa::rejects_legacy_public_keys(dep.as_ref()),
                    Error::<T>::NotRegistered
                );
                T::OnRegister::on_record_stateless_pq_parent(dep)?;
                StatelessPqAuthorities::<T>::insert(dep, ());
            }
        }
        T::OnRegister::on_register_derived(&account, owner, &descriptor)?;
        let deposit: BalanceOf<T> = if full_override {
            Default::default()
        } else {
            HashedAccountRegistrationDeposit::<T>::get()
        };
        if !deposit.is_zero() {
            T::Currency::reserve(deposit_payer, deposit)?;
        }
        Self::retain_account_and_alias(&account);
        DerivedAuthorities::<T>::insert(
            &account,
            DerivedAuthorityRecord {
                descriptor,
                pq_dependencies,
                depth,
                nodes,
            },
        );
        VerifiedDerivedPq::<T>::insert(&account, ());
        Self::deposit_event(Event::DerivedProtected {
            account,
            sponsor: deposit_payer.clone(),
            deposit,
        });
        Ok(())
    }

    /// Check an authenticated ML-DSA or Falcon identity against current chain state.
    pub fn check_mldsa_authorization(
        account: &AccountId32,
        profile: u8,
        public_key: &[u8],
        generation: u64,
        next_commitment: [u8; 64],
    ) -> Result<ValidatedMlDsaProof, DispatchError> {
        Self::check_mldsa_authorization_with_override(
            account,
            profile,
            public_key,
            generation,
            next_commitment,
            false,
        )
    }

    fn check_fixed_pq_authorization(
        account: &AccountId32,
        profile: u8,
        public_key: &[u8],
        generation: u64,
        next_commitment: [u8; 64],
        mode: SudoOverrideMode,
    ) -> Result<ValidatedMlDsaProof, DispatchError> {
        let valid_binding = if profile == subtensor_hashed::mldsa::FIXED_ALGORITHM {
            let Ok(pk) = public_key.try_into() else {
                return Err(Error::<T>::WrongCommitment.into());
            };
            subtensor_hashed::mldsa::Header {
                account: account.clone().into(),
                version: subtensor_hashed::mldsa::VERSION,
                algorithm: profile,
                generation,
                public_key: pk,
                next_commitment,
            }
            .is_valid_fixed_binding()
        } else {
            subtensor_hashed::falcon::Header {
                account: account.clone().into(),
                version: subtensor_hashed::falcon::VERSION,
                algorithm: profile,
                generation,
                public_key: public_key.to_vec(),
                next_commitment,
            }
            .is_valid_fixed_binding()
        };
        ensure!(valid_binding, Error::<T>::WrongCommitment);
        let mut auto_register_descriptor = None;
        if !subtensor_hashed::mldsa::rejects_legacy_public_keys(account.as_ref()) {
            if let Some(record) = MlDsaAccounts::<T>::get(account) {
                ensure!(
                    record.descriptor.is_supported() && record.descriptor.algorithm == profile,
                    Error::<T>::UnsupportedDescriptor
                );
                ensure!(record.generation == 0, Error::<T>::WrongGeneration);
                ensure!(
                    record.descriptor.initial_commitment == next_commitment
                        && record.commitment == next_commitment,
                    Error::<T>::WrongCommitment
                );
            } else {
                ensure!(mode.is_full(), Error::<T>::NotRegistered);
                Self::check_new_kind(account)?;
                auto_register_descriptor = Some(subtensor_hashed::mldsa::Descriptor {
                    version: subtensor_hashed::mldsa::VERSION,
                    algorithm: profile,
                    initial_commitment: next_commitment,
                });
            }
        }
        Ok(ValidatedMlDsaProof {
            account: account.clone(),
            profile,
            generation,
            commitment: next_commitment,
            next_commitment,
            auto_register_descriptor,
        })
    }

    /// Same as [`Self::check_mldsa_authorization`], optionally permitting an active Sudo call
    /// when `T::Enabled` is `false` so a quantum Sudo key can never brick itself.
    pub fn check_mldsa_authorization_with_override(
        account: &AccountId32,
        profile: u8,
        public_key: &[u8],
        generation: u64,
        next_commitment: [u8; 64],
        allow_when_disabled: bool,
    ) -> Result<ValidatedMlDsaProof, DispatchError> {
        Self::check_mldsa_authorization_with_mode(
            account,
            profile,
            public_key,
            generation,
            next_commitment,
            SudoOverrideMode::from_bool(allow_when_disabled),
        )
    }

    /// Same as [`Self::check_mldsa_authorization`], applying granular [`SudoOverrideMode`].
    pub fn check_mldsa_authorization_with_mode(
        account: &AccountId32,
        profile: u8,
        public_key: &[u8],
        generation: u64,
        next_commitment: [u8; 64],
        mode: SudoOverrideMode,
    ) -> Result<ValidatedMlDsaProof, DispatchError> {
        let ticket = Self::check_mldsa_authorization_pre_verify(
            account,
            profile,
            public_key,
            generation,
            next_commitment,
            mode,
        )?;
        Self::check_mldsa_auto_register_ready(&ticket)?;
        Ok(ticket)
    }

    /// Cheap pre-signature checks for ML-DSA / Falcon authorization, deliberately omitting
    /// `OnRegister::can_auto_register` so unauthenticated transaction-pool submissions cannot
    /// trigger broad owner/proxy/order/alias scans before signature verification succeeds.
    pub fn check_mldsa_authorization_pre_verify(
        account: &AccountId32,
        profile: u8,
        public_key: &[u8],
        generation: u64,
        next_commitment: [u8; 64],
        mode: SudoOverrideMode,
    ) -> Result<ValidatedMlDsaProof, DispatchError> {
        ensure!(
            mode.allows_disabled_pause() || T::Enabled::get(),
            Error::<T>::Disabled
        );
        if profile == subtensor_hashed::mldsa::FIXED_ALGORITHM
            || subtensor_hashed::falcon::is_fixed_profile(profile)
        {
            return Self::check_fixed_pq_authorization(
                account,
                profile,
                public_key,
                generation,
                next_commitment,
                mode,
            );
        }
        let commitment = if subtensor_hashed::falcon::is_supported_profile(profile) {
            subtensor_hashed::falcon::commitment(profile, public_key)
                .map_err(|_| Error::<T>::WrongCommitment)?
        } else {
            ensure!(
                subtensor_hashed::mldsa::is_account_profile(profile),
                Error::<T>::UnsupportedDescriptor
            );
            let public_key = public_key
                .try_into()
                .map_err(|_| Error::<T>::WrongCommitment)?;
            subtensor_hashed::mldsa::key_commitment(public_key)
        };
        if let Some(record) = MlDsaAccounts::<T>::get(account) {
            ensure!(
                record.descriptor.is_supported() && record.descriptor.algorithm == profile,
                Error::<T>::UnsupportedDescriptor
            );
            ensure!(
                record.generation != u64::MAX,
                Error::<T>::GenerationExhausted
            );
            ensure!(record.generation == generation, Error::<T>::WrongGeneration);
            ensure!(record.commitment == commitment, Error::<T>::WrongCommitment);
            ensure!(
                record
                    .descriptor
                    .accepts_next_commitment(&record.commitment, &next_commitment),
                Error::<T>::InvalidNextCommitment
            );
            return Ok(ValidatedMlDsaProof {
                account: account.clone(),
                profile,
                generation,
                commitment: record.commitment,
                next_commitment,
                auto_register_descriptor: None,
            });
        }

        let full_override = mode.is_full();
        ensure!(full_override || T::Enabled::get(), Error::<T>::Disabled);
        ensure!(generation == 0, Error::<T>::NotRegistered);
        if !full_override {
            let deposit = HashedAccountRegistrationDeposit::<T>::get();
            ensure!(
                T::Currency::can_reserve(account, deposit),
                Error::<T>::NotRegistered
            );
        }
        ensure!(
            full_override || subtensor_hashed::mldsa::rejects_legacy_public_keys(account.as_ref()),
            Error::<T>::NotRegistered
        );
        Self::check_new_kind(account)?;
        let descriptor = subtensor_hashed::mldsa::Descriptor {
            version: subtensor_hashed::mldsa::VERSION,
            algorithm: profile,
            initial_commitment: commitment,
        };
        ensure!(
            descriptor.is_supported() && !descriptor.is_stateless(),
            Error::<T>::UnsupportedDescriptor
        );
        ensure!(
            AccountId32::new(subtensor_hashed::mldsa::account_id(&descriptor)) == *account,
            Error::<T>::WrongCommitment
        );
        ensure!(
            descriptor.accepts_next_commitment(&commitment, &next_commitment),
            Error::<T>::InvalidNextCommitment
        );
        Ok(ValidatedMlDsaProof {
            account: account.clone(),
            profile,
            generation: 0,
            commitment,
            next_commitment,
            auto_register_descriptor: Some(descriptor),
        })
    }

    /// Post-signature readiness check for generation-0 ML-DSA / Falcon auto-registration.
    /// Must be called after cryptographic signature verification succeeds.
    pub fn check_mldsa_auto_register_ready(validated: &ValidatedMlDsaProof) -> DispatchResult {
        if validated.is_auto_register() {
            T::OnRegister::can_auto_register(&validated.account, true, None)?;
        }
        Ok(())
    }

    /// Consume in transaction-extension preparation, outside inner-call rollback.
    pub fn advance_mldsa(validated: &ValidatedMlDsaProof) -> DispatchResult {
        Self::advance_mldsa_with_override(validated, false)
    }

    /// Same as [`Self::advance_mldsa`], optionally permitting an active Sudo call when
    /// `T::Enabled` is `false`.
    pub fn advance_mldsa_with_override(
        validated: &ValidatedMlDsaProof,
        allow_when_disabled: bool,
    ) -> DispatchResult {
        Self::advance_mldsa_with_mode(validated, SudoOverrideMode::from_bool(allow_when_disabled))
    }

    /// Same as [`Self::advance_mldsa`], applying granular [`SudoOverrideMode`].
    pub fn advance_mldsa_with_mode(
        validated: &ValidatedMlDsaProof,
        mode: SudoOverrideMode,
    ) -> DispatchResult {
        ensure!(
            mode.allows_disabled_pause() || T::Enabled::get(),
            Error::<T>::Disabled
        );
        let full_override = mode.is_full();
        if validated.profile == subtensor_hashed::mldsa::FIXED_ALGORITHM
            || subtensor_hashed::falcon::is_fixed_profile(validated.profile)
        {
            if let Some(descriptor) = validated.auto_register_descriptor {
                ensure!(full_override, Error::<T>::NotRegistered);
                if let Some(existing) = MlDsaAccounts::<T>::get(&validated.account) {
                    ensure!(
                        existing.descriptor == descriptor,
                        Error::<T>::DescriptorMismatch
                    );
                    return Ok(());
                }
                return frame_support::storage::with_transaction(|| {
                    let result = (|| -> DispatchResult {
                        Self::check_new_kind(&validated.account)?;
                        T::OnRegister::on_auto_register(&validated.account, true, None)?;
                        frame_system::Pallet::<T>::inc_providers(&validated.account);
                        EvmAliases::<T>::insert(
                            Self::evm_alias(&validated.account),
                            &validated.account,
                        );
                        MlDsaAccounts::<T>::insert(
                            &validated.account,
                            MlDsaAccountRecord {
                                descriptor,
                                generation: 0,
                                commitment: descriptor.initial_commitment,
                            },
                        );
                        Self::deposit_event(Event::RegisteredMlDsa {
                            account: validated.account.clone(),
                            sponsor: validated.account.clone(),
                            deposit: Default::default(),
                        });
                        Ok(())
                    })();
                    match result {
                        Ok(()) => frame_support::storage::TransactionOutcome::Commit(Ok(())),
                        Err(err) => frame_support::storage::TransactionOutcome::Rollback(Err(err)),
                    }
                });
            }
            if !MlDsaAccounts::<T>::contains_key(&validated.account) {
                ensure!(
                    subtensor_hashed::mldsa::rejects_legacy_public_keys(validated.account.as_ref()),
                    Error::<T>::NotRegistered
                );
                if frame_system::Pallet::<T>::account_nonce(&validated.account)
                    == Default::default()
                {
                    frame_system::Pallet::<T>::inc_sufficients(&validated.account);
                }
            } else if frame_system::Pallet::<T>::account_nonce(&validated.account) <= 1u32.into() {
                RegistrationSponsor::<T>::remove(&validated.account);
            }
            return Ok(());
        }
        if let Some(descriptor) = validated.auto_register_descriptor {
            ensure!(full_override || T::Enabled::get(), Error::<T>::Disabled);
            ensure!(validated.generation == 0, Error::<T>::WrongGeneration);
            ensure!(
                descriptor.algorithm == validated.profile
                    && descriptor
                        .accepts_next_commitment(&validated.commitment, &validated.next_commitment),
                Error::<T>::InvalidNextCommitment
            );
            return frame_support::storage::with_transaction(|| {
                let result = (|| -> DispatchResult {
                    Self::check_new_kind(&validated.account)?;
                    let deposit = if full_override {
                        Default::default()
                    } else {
                        let deposit = HashedAccountRegistrationDeposit::<T>::get();
                        T::Currency::reserve(&validated.account, deposit)?;
                        deposit
                    };
                    T::OnRegister::on_auto_register(&validated.account, true, None)?;
                    frame_system::Pallet::<T>::inc_providers(&validated.account);
                    EvmAliases::<T>::insert(
                        Self::evm_alias(&validated.account),
                        &validated.account,
                    );
                    MlDsaAccounts::<T>::insert(
                        &validated.account,
                        MlDsaAccountRecord {
                            descriptor,
                            generation: 1,
                            commitment: validated.next_commitment,
                        },
                    );
                    Self::deposit_event(Event::RegisteredMlDsa {
                        account: validated.account.clone(),
                        sponsor: validated.account.clone(),
                        deposit,
                    });
                    Ok(())
                })();
                match result {
                    Ok(()) => frame_support::storage::TransactionOutcome::Commit(Ok(())),
                    Err(err) => frame_support::storage::TransactionOutcome::Rollback(Err(err)),
                }
            });
        }
        let generation = validated
            .generation
            .checked_add(1)
            .ok_or(Error::<T>::GenerationExhausted)?;
        MlDsaAccounts::<T>::try_mutate(&validated.account, |entry| -> DispatchResult {
            let record = entry.as_mut().ok_or(Error::<T>::NotRegistered)?;
            ensure!(
                record.generation == validated.generation,
                Error::<T>::WrongGeneration
            );
            ensure!(
                record.commitment == validated.commitment,
                Error::<T>::WrongCommitment
            );
            ensure!(
                record.descriptor.algorithm == validated.profile
                    && record
                        .descriptor
                        .accepts_next_commitment(&record.commitment, &validated.next_commitment),
                Error::<T>::InvalidNextCommitment
            );
            record.generation = generation;
            record.commitment = validated.next_commitment;
            Ok(())
        })?;
        if validated.generation == 0 {
            RegistrationSponsor::<T>::remove(&validated.account);
        }
        Ok(())
    }
}
