#![no_main]
extern crate alloc;
extern crate serde;
use alloc::vec::Vec;
use pq_seed_statement::PublicInputs;

risc0_zkvm::guest::entry!(main);

fn main() {
    let input: PublicInputs = risc0_zkvm::guest::env::read();
    let seed: Vec<u8> = risc0_zkvm::guest::env::read();
    let path: Vec<u8> = risc0_zkvm::guest::env::read();
    let pq_public: Vec<u8> = risc0_zkvm::guest::env::read();
    let output = pq_seed_statement::prove_ledger_statement(
        seed.try_into().expect("64-byte BIP39 seed"),
        path,
        input,
        &pq_public,
    );
    risc0_zkvm::guest::env::commit_slice(&output.journal());
}
