#![no_main]
extern crate alloc;
extern crate serde;
use alloc::vec::Vec;
use pq_statement::PublicInputs;

risc0_zkvm::guest::entry!(main);

fn read<T: serde::de::DeserializeOwned>() -> T {
    risc0_zkvm::guest::env::read()
}

fn main() {
    let input: PublicInputs = read();
    let mini: [u8; 32] = read();
    let pq_public: Vec<u8> = read();
    let output = pq_statement::prove_mini_statement(mini, input, &pq_public);
    risc0_zkvm::guest::env::commit_slice(&output.journal());
}
