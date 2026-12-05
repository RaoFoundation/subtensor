//! Minimal no_std module exposing the exact production migration verifier.
#![no_std]
extern crate alloc;

use pallet_pq_keys::{MigrationProofStatement, MigrationProofVerifier, Risc0Verifier};

#[cfg(target_arch = "wasm32")]
#[global_allocator]
static ALLOCATOR: dlmalloc::GlobalDlmalloc = dlmalloc::GlobalDlmalloc;

#[cfg(target_arch = "wasm32")]
#[panic_handler]
fn panic(_info: &core::panic::PanicInfo) -> ! {
    core::arch::wasm32::unreachable()
}

/// Bump-allocate an input buffer for the engine benchmark.
#[unsafe(no_mangle)]
pub extern "C" fn alloc(len: usize) -> *mut u8 {
    let mut data = alloc::vec::Vec::with_capacity(len);
    let ptr = data.as_mut_ptr();
    core::mem::forget(data);
    ptr
}

/// Input: LE32 length || statement byte || LE32 length || journal || receipt.
#[unsafe(no_mangle)]
pub extern "C" fn pq_verify(ptr: *const u8, len: usize) -> bool {
    let data = unsafe { core::slice::from_raw_parts(ptr, len) };
    let mut offset = 0usize;
    let mut read = || {
        let end = offset.checked_add(4)?;
        let n = u32::from_le_bytes(data.get(offset..end)?.try_into().ok()?) as usize;
        offset = end;
        let end = offset.checked_add(n)?;
        let out = data.get(offset..end)?;
        offset = end;
        Some(out)
    };
    let result = (|| {
        let statement = match read()? {
            [0] => MigrationProofStatement::MiniSecret,
            [2] => MigrationProofStatement::Seed(pallet_pq_keys::SeedStatement::LedgerEd25519Bip32),
            [0x10] => MigrationProofStatement::Evm,
            _ => return None,
        };
        Some(Risc0Verifier::verify_statement(statement, read()?, read()?))
    })();
    if offset != len {
        return false;
    }
    result == Some(true)
}
