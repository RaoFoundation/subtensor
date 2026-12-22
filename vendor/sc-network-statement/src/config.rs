// This file is part of Substrate.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: GPL-3.0-or-later WITH Classpath-exception-2.0

// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License for more details.

// You should have received a copy of the GNU General Public License
// along with this program. If not, see <https://www.gnu.org/licenses/>.

//! Configuration of the statement protocol

use std::time;

/// Fallback propagation tick (live admissions also wake gossip immediately via `Notify`).
pub(crate) const PROPAGATE_TIMEOUT: time::Duration = time::Duration::from_millis(1000);

/// Maximum number of known statement hashes to keep per peer (~2 MiB/peer).
pub const MAX_KNOWN_STATEMENTS: usize = 65_536;

/// Maximum allowed size for a statement notification (1 MiB).
pub const MAX_STATEMENT_NOTIFICATION_SIZE: u64 = 1024 * 1024;

/// Maximum number of pending statement validations queued at once.
pub const MAX_PENDING_STATEMENTS: usize = 4_096;

/// Maximum total encoded bytes of pending statement validations queued at once (32 MiB).
pub const MAX_PENDING_BYTES: usize = 32 * 1024 * 1024;

/// Default maximum statements per second per peer before throttling.
pub const DEFAULT_STATEMENTS_PER_SECOND: u32 = 256;

/// Burst capacity coefficient for the per-peer rate limiter.
pub const STATEMENTS_BURST_COEFFICIENT: u32 = 4;
