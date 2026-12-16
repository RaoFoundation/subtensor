//! Signer for an existing AccountId32 with an on-chain PQ key binding.

use crate::{
    error::CoreError,
    keys::{
        MlDsa44PqMigrationKeypair, MlDsa44PqMigrationSignature, P384RollingKeypair,
        P384RollingSignature, P384TransitionSignature, PqMigrationKeypair, PqMigrationSignature,
        SlhPqMigrationKeypair, SlhPqMigrationSignature,
    },
};

#[derive(Clone)]
pub struct PqMigrationSigner {
    key: PqMigrationKeypair,
    address: [u8; 32],
}

impl PqMigrationSigner {
    pub fn new(key: PqMigrationKeypair, address: [u8; 32]) -> Self {
        Self { key, address }
    }

    pub fn address(&self) -> [u8; 32] {
        self.address
    }

    pub fn public_key(&self) -> &[u8; 1952] {
        self.key.public_key()
    }

    pub fn sign(&self, payload: &[u8]) -> Result<PqMigrationSignature, CoreError> {
        self.key.sign_for_address(self.address, payload)
    }

    pub fn sign_reveal(&self, payload: &[u8]) -> Result<Vec<u8>, CoreError> {
        self.key
            .sign_for_address_with_commitment_reveal(self.address, payload)
    }

    pub fn p384_rolling_keypair(&self, index: u32) -> P384RollingKeypair {
        self.key.p384_rolling_keypair(index)
    }

    pub fn recover_p384_rolling(
        &self,
        expected_commitment: [u8; 32],
        start_index: u32,
        max_steps: u32,
    ) -> Option<P384RollingKeypair> {
        self.key
            .recover_p384_rolling(expected_commitment, start_index, max_steps)
    }

    pub fn sign_p384_rolling(
        &self,
        index: u32,
        payload: &[u8],
    ) -> Result<P384RollingSignature, CoreError> {
        self.key
            .p384_rolling_keypair(index)
            .sign_next_owned(payload)
    }

    pub fn sign_p384_transition(
        &self,
        index: u32,
        payload: &[u8],
        next_alg: u8,
        next_hash: [u8; 32],
    ) -> Result<P384TransitionSignature, CoreError> {
        self.key
            .p384_rolling_keypair(index)
            .sign_transition(payload, next_alg, next_hash)
    }

    pub fn key(&self) -> &PqMigrationKeypair {
        &self.key
    }

    pub fn into_parts(self) -> (PqMigrationKeypair, [u8; 32]) {
        (self.key, self.address)
    }
}

#[derive(Clone)]
pub struct SlhPqMigrationSigner {
    key: SlhPqMigrationKeypair,
    address: [u8; 32],
}

impl SlhPqMigrationSigner {
    pub fn new(key: SlhPqMigrationKeypair, address: [u8; 32]) -> Self {
        Self { key, address }
    }

    pub fn address(&self) -> [u8; 32] {
        self.address
    }

    pub fn public_key(&self) -> &[u8; 32] {
        self.key.public_key()
    }

    pub fn sign(&self, payload: &[u8]) -> Result<SlhPqMigrationSignature, CoreError> {
        self.key.sign_for_address(self.address, payload)
    }

    pub fn into_parts(self) -> (SlhPqMigrationKeypair, [u8; 32]) {
        (self.key, self.address)
    }
}

#[derive(Clone)]
pub struct MlDsa44PqMigrationSigner {
    key: MlDsa44PqMigrationKeypair,
    address: [u8; 32],
}

impl MlDsa44PqMigrationSigner {
    pub fn new(key: MlDsa44PqMigrationKeypair, address: [u8; 32]) -> Self {
        Self { key, address }
    }

    pub fn address(&self) -> [u8; 32] {
        self.address
    }

    pub fn public_key(&self) -> &[u8; 1312] {
        self.key.public_key()
    }

    pub fn sign(&self, payload: &[u8]) -> Result<MlDsa44PqMigrationSignature, CoreError> {
        self.key.sign_for_address(self.address, payload)
    }

    pub fn into_parts(self) -> (MlDsa44PqMigrationKeypair, [u8; 32]) {
        (self.key, self.address)
    }
}
