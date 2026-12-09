#![no_main]
extern crate alloc;
use alloc::vec::Vec;

risc0_zkvm::guest::entry!(main);

fn main() {
    let statement: u8 = risc0_zkvm::guest::env::read();
    let address: Vec<u8> = risc0_zkvm::guest::env::read();
    let pq_scheme: u8 = risc0_zkvm::guest::env::read();
    let pq_public_hash: [u8; 32] = risc0_zkvm::guest::env::read();
    let genesis_hash: [u8; 32] = risc0_zkvm::guest::env::read();
    let pq_public: Vec<u8> = risc0_zkvm::guest::env::read();
    let secret_kind: u8 = risc0_zkvm::guest::env::read();
    let secret: Vec<u8> = risc0_zkvm::guest::env::read();
    let passphrase: Vec<u8> = risc0_zkvm::guest::env::read();
    let path: Vec<u8> = risc0_zkvm::guest::env::read();

    let journal = pq_mnemonic_statement::prove_mnemonic_statement(
        statement,
        &address,
        pq_scheme,
        pq_public_hash,
        genesis_hash,
        &pq_public,
        secret_kind,
        &secret,
        &passphrase,
        &path,
    );
    risc0_zkvm::guest::env::commit_slice(&journal);
}
