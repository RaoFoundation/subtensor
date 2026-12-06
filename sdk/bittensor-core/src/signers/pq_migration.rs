//! Signer for an existing AccountId32 with an on-chain PQ key binding.

use crate::{
    error::CoreError,
    keys::{
        PqMigrationKeypair, PqMigrationSignature, SlhPqMigrationKeypair, SlhPqMigrationSignature,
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

    pub fn key(&self) -> &PqMigrationKeypair {
        &self.key
    }

    pub fn into_parts(self) -> (PqMigrationKeypair, [u8; 32]) {
        (self.key, self.address)
    }
}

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
