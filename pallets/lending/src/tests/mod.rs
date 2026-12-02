//! Tests of the lending pallet on the real `pallet_subtensor` and swap pallets.

pub(crate) mod mock;
pub(crate) mod setup;

mod close;
mod coldkey_swap;
mod dissolution;
mod expiry;
mod fuzz;
mod interest;
mod open;
mod params;
mod try_state;
mod views;
