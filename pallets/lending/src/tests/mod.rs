//! Tests of the lending pallet on the real `pallet_subtensor` and swap pallets.

pub(crate) mod mock;
pub(crate) mod setup;

mod block_start;
mod buy_back_margin;
mod buy_long;
mod close;
mod coldkey_swap;
mod dissolution;
mod expiry;
mod expiry_squeeze;
mod flat_rate;
mod fuzz;
mod interest;
mod karl_settlement;
mod lift_shorts;
mod long_attacks;
mod long_close;
mod long_cover;
mod long_default;
mod long_dissolution;
mod long_hotkey;
mod long_interest;
mod long_interest_alpha_sold;
mod long_open;
mod long_overflow;
mod open;
mod params;
mod ranking;
mod schedule;
mod slow_price;
mod try_state;
mod views;
mod wide_bounds;
