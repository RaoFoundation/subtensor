//! Self-contained Negentropy v1 (`0x61`) range-based set reconciliation.
//!
//! Uses `sp_core::hashing::sha2_256` with zero external dependencies and `#![forbid(unsafe_code)]`.

#![forbid(unsafe_code)]

use sp_core::hashing::sha2_256;
use std::{cmp::Ordering, collections::HashSet, fmt};

const PROTOCOL_VERSION: u8 = 0x61;
const ID_SIZE: usize = 32;
const FINGERPRINT_SIZE: usize = 16;
const BUCKETS: usize = 16;
const DOUBLE_BUCKETS: usize = BUCKETS * 2;
const MIN_FRAME_SIZE: u64 = 4_096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    FrameSizeLimitTooSmall,
    NotSealed,
    AlreadySealed,
    BadProtocolVersion,
    ParseEndsPrematurely,
    UnexpectedMode,
    IdTooLong,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FrameSizeLimitTooSmall => write!(f, "frame size limit too small"),
            Self::NotSealed => write!(f, "storage not sealed"),
            Self::AlreadySealed => write!(f, "storage already sealed"),
            Self::BadProtocolVersion => write!(f, "unsupported negentropy protocol version"),
            Self::ParseEndsPrematurely => write!(f, "negentropy frame truncated"),
            Self::UnexpectedMode => write!(f, "unexpected negentropy mode"),
            Self::IdTooLong => write!(f, "bound id prefix exceeds 32 bytes"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Id([u8; ID_SIZE]);

impl Id {
    pub const fn from_byte_array(bytes: [u8; ID_SIZE]) -> Self {
        Self(bytes)
    }

    pub const fn to_bytes(self) -> [u8; ID_SIZE] {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Item {
    timestamp: u64,
    id: Id,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Bound {
    timestamp: u64,
    id_len: usize,
    id_prefix: [u8; ID_SIZE],
}

impl Bound {
    const fn with_timestamp(timestamp: u64) -> Self {
        Self {
            timestamp,
            id_len: 0,
            id_prefix: [0u8; ID_SIZE],
        }
    }

    fn with_timestamp_and_prefix(timestamp: u64, prefix: &[u8]) -> Result<Self, Error> {
        if prefix.len() > ID_SIZE {
            return Err(Error::IdTooLong);
        }
        let mut id_prefix = [0u8; ID_SIZE];
        if let Some(dst) = id_prefix.get_mut(..prefix.len()) {
            dst.copy_from_slice(prefix);
        }
        Ok(Self {
            timestamp,
            id_len: prefix.len(),
            id_prefix,
        })
    }

    fn minimal_between(prev: &Item, curr: &Item) -> Self {
        if curr.timestamp != prev.timestamp {
            return Self::with_timestamp(curr.timestamp);
        }
        let mut prefix_len = 0usize;
        while prefix_len < ID_SIZE {
            let a = prev.id.0.get(prefix_len).copied().unwrap_or(0);
            let b = curr.id.0.get(prefix_len).copied().unwrap_or(0);
            prefix_len = prefix_len.saturating_add(1);
            if a != b {
                break;
            }
        }
        let mut id_prefix = [0u8; ID_SIZE];
        if let (Some(dst), Some(src)) =
            (id_prefix.get_mut(..prefix_len), curr.id.0.get(..prefix_len))
        {
            dst.copy_from_slice(src);
        }
        Self {
            timestamp: curr.timestamp,
            id_len: prefix_len,
            id_prefix,
        }
    }

    fn prefix(&self) -> &[u8] {
        self.id_prefix.get(..self.id_len).unwrap_or(&[])
    }

    fn cmp_item(&self, item: &Item) -> Ordering {
        match item.timestamp.cmp(&self.timestamp) {
            Ordering::Equal => item.id.0.as_slice().cmp(self.prefix()),
            ord => ord,
        }
    }
}

/// 256-bit modular accumulator (4 little-endian u64 lanes).
#[derive(Default)]
struct Accumulator([u64; 4]);

impl Accumulator {
    fn add_id(&mut self, id: &[u8; ID_SIZE]) {
        let mut carry = 0u64;
        for (i, lane) in self.0.iter_mut().enumerate() {
            let off = i.saturating_mul(8);
            let chunk: [u8; 8] = id
                .get(off..off.saturating_add(8))
                .and_then(|s| s.try_into().ok())
                .unwrap_or([0u8; 8]);
            let rhs = u64::from_le_bytes(chunk);
            let (s1, c1) = lane.overflowing_add(rhs);
            let (s2, c2) = s1.overflowing_add(carry);
            *lane = s2;
            carry = u64::from(c1 || c2);
        }
    }

    fn fingerprint(&self, count: usize) -> [u8; FINGERPRINT_SIZE] {
        let mut buf = Vec::with_capacity(ID_SIZE + 10);
        for lane in self.0 {
            buf.extend_from_slice(&lane.to_le_bytes());
        }
        encode_var_int_into(count as u64, &mut buf);
        let digest = sha2_256(&buf);
        let mut fp = [0u8; FINGERPRINT_SIZE];
        if let Some(src) = digest.get(..FINGERPRINT_SIZE) {
            fp.copy_from_slice(src);
        }
        fp
    }
}

/// Sorted, sealed in-memory snapshot of `(timestamp_ms, id)` pairs.
pub struct NegentropyStorageVector {
    items: Vec<Item>,
    sealed: bool,
}

impl NegentropyStorageVector {
    pub fn new() -> Self {
        Self {
            items: Vec::new(),
            sealed: false,
        }
    }

    pub fn insert(&mut self, timestamp: u64, id: Id) -> Result<(), Error> {
        if self.sealed {
            return Err(Error::AlreadySealed);
        }
        self.items.push(Item { timestamp, id });
        Ok(())
    }

    pub fn seal(&mut self) -> Result<(), Error> {
        if self.sealed {
            return Err(Error::AlreadySealed);
        }
        self.items.sort_unstable();
        self.items.dedup();
        self.sealed = true;
        Ok(())
    }

    fn size(&self) -> Result<usize, Error> {
        if !self.sealed {
            return Err(Error::NotSealed);
        }
        Ok(self.items.len())
    }

    fn find_lower_bound(&self, first: usize, last: usize, bound: &Bound) -> usize {
        let end = last.min(self.items.len());
        let start = first.min(end);
        let slice = self.items.get(start..end).unwrap_or(&[]);
        start.saturating_add(slice.partition_point(|item| bound.cmp_item(item) == Ordering::Less))
    }

    fn fingerprint(&self, lower: usize, upper: usize) -> [u8; FINGERPRINT_SIZE] {
        let mut acc = Accumulator::default();
        let slice = self.items.get(lower..upper).unwrap_or(&[]);
        for item in slice {
            acc.add_id(&item.id.0);
        }
        acc.fingerprint(slice.len())
    }
}

impl Default for NegentropyStorageVector {
    fn default() -> Self {
        Self::new()
    }
}

enum StorageRef<'a> {
    Borrowed(&'a NegentropyStorageVector),
    Owned(NegentropyStorageVector),
}

impl StorageRef<'_> {
    fn as_ref(&self) -> &NegentropyStorageVector {
        match self {
            Self::Borrowed(s) => s,
            Self::Owned(s) => s,
        }
    }
}

/// Negentropy v1 session (initiator or stateless responder).
pub struct Negentropy<'a> {
    storage: StorageRef<'a>,
    frame_size_limit: u64,
    is_initiator: bool,
    last_timestamp_in: u64,
    last_timestamp_out: u64,
}

impl<'a> Negentropy<'a> {
    pub fn borrowed(
        storage: &'a NegentropyStorageVector,
        frame_size_limit: u64,
    ) -> Result<Self, Error> {
        if frame_size_limit != 0 && frame_size_limit < MIN_FRAME_SIZE {
            return Err(Error::FrameSizeLimitTooSmall);
        }
        Ok(Self {
            storage: StorageRef::Borrowed(storage),
            frame_size_limit,
            is_initiator: false,
            last_timestamp_in: 0,
            last_timestamp_out: 0,
        })
    }

    pub fn owned(storage: NegentropyStorageVector, frame_size_limit: u64) -> Result<Self, Error> {
        if frame_size_limit != 0 && frame_size_limit < MIN_FRAME_SIZE {
            return Err(Error::FrameSizeLimitTooSmall);
        }
        Ok(Self {
            storage: StorageRef::Owned(storage),
            frame_size_limit,
            is_initiator: false,
            last_timestamp_in: 0,
            last_timestamp_out: 0,
        })
    }

    pub fn initiate(&mut self) -> Result<Vec<u8>, Error> {
        self.is_initiator = true;
        self.last_timestamp_out = 0;
        let size = self.storage.as_ref().size()?;
        let mut out = vec![PROTOCOL_VERSION];
        self.split_range(0, size, &Bound::with_timestamp(u64::MAX), &mut out);
        Ok(out)
    }

    pub fn reconcile(&mut self, query: &[u8]) -> Result<Vec<u8>, Error> {
        self.reconcile_aux(query, &mut Vec::new(), &mut Vec::new())
    }

    pub fn reconcile_with_ids(
        &mut self,
        query: &[u8],
        have_ids: &mut Vec<Id>,
        need_ids: &mut Vec<Id>,
    ) -> Result<Option<Vec<u8>>, Error> {
        let out = self.reconcile_aux(query, have_ids, need_ids)?;
        if out.len() <= 1 {
            Ok(None)
        } else {
            Ok(Some(out))
        }
    }

    fn reconcile_aux(
        &mut self,
        mut query: &[u8],
        have_ids: &mut Vec<Id>,
        need_ids: &mut Vec<Id>,
    ) -> Result<Vec<u8>, Error> {
        self.last_timestamp_in = 0;
        self.last_timestamp_out = 0;

        let version = take_byte(&mut query)?;
        if version != PROTOCOL_VERSION {
            return Err(Error::BadProtocolVersion);
        }

        let storage_size = self.storage.as_ref().size()?;
        let mut full_output = vec![PROTOCOL_VERSION];
        let mut prev_bound = Bound::with_timestamp(0);
        let mut prev_index = 0usize;
        let mut skip = false;

        while !query.is_empty() {
            let curr_bound = self.decode_bound(&mut query)?;
            let mode = decode_var_int(&mut query)?;

            let lower = prev_index;
            let upper =
                self.storage
                    .as_ref()
                    .find_lower_bound(prev_index, storage_size, &curr_bound);

            let mut range_out = Vec::new();
            match mode {
                // Mode::Skip
                0 => {
                    skip = true;
                }
                // Mode::Fingerprint
                1 => {
                    let their_fp = take_bytes(&mut query, FINGERPRINT_SIZE)?;
                    let our_fp = self.storage.as_ref().fingerprint(lower, upper);
                    if their_fp != our_fp {
                        if skip {
                            skip = false;
                            self.encode_bound(&prev_bound, &mut range_out);
                            encode_var_int_into(0, &mut range_out);
                        }
                        self.split_range(lower, upper, &curr_bound, &mut range_out);
                    } else {
                        skip = true;
                    }
                }
                // Mode::IdList
                2 => {
                    let num_ids = decode_var_int(&mut query)?;
                    if num_ids > (query.len() / ID_SIZE) as u64 {
                        return Err(Error::ParseEndsPrematurely);
                    }
                    let count = num_ids as usize;
                    let mut their_elems = HashSet::with_capacity(count);
                    for _ in 0..count {
                        let raw = take_bytes(&mut query, ID_SIZE)?;
                        let arr: [u8; ID_SIZE] =
                            raw.try_into().map_err(|_| Error::ParseEndsPrematurely)?;
                        their_elems.insert(Id(arr));
                    }

                    if self.is_initiator {
                        skip = true;
                        let slice = self.storage.as_ref().items.get(lower..upper).unwrap_or(&[]);
                        for item in slice {
                            if !their_elems.remove(&item.id) {
                                have_ids.push(item.id);
                            }
                        }
                        need_ids.extend(their_elems);
                    } else {
                        if skip {
                            skip = false;
                            self.encode_bound(&prev_bound, &mut range_out);
                            encode_var_int_into(0, &mut range_out);
                        }
                        let mut response_ids = Vec::new();
                        let mut end_bound = curr_bound.clone();
                        let slice = self.storage.as_ref().items.get(lower..upper).unwrap_or(&[]);
                        for (idx, item) in slice.iter().enumerate() {
                            if self.exceeded_frame_size_limit(
                                full_output
                                    .len()
                                    .saturating_add(range_out.len())
                                    .saturating_add(response_ids.len().saturating_mul(ID_SIZE)),
                            ) {
                                end_bound = Bound::with_timestamp(item.timestamp);
                                prev_index = lower.saturating_add(idx);
                                break;
                            }
                            if !their_elems.contains(&item.id) {
                                response_ids.push(item.id);
                            }
                        }
                        self.encode_bound(&end_bound, &mut range_out);
                        encode_var_int_into(2, &mut range_out);
                        encode_var_int_into(response_ids.len() as u64, &mut range_out);
                        for id in response_ids {
                            range_out.extend_from_slice(&id.0);
                        }
                        if end_bound != curr_bound {
                            self.encode_bound(&curr_bound, &mut range_out);
                            encode_var_int_into(1, &mut range_out);
                            let fp = self.storage.as_ref().fingerprint(prev_index, upper);
                            range_out.extend_from_slice(&fp);
                        }
                    }
                }
                _ => return Err(Error::UnexpectedMode),
            }

            if self.exceeded_frame_size_limit(full_output.len().saturating_add(range_out.len())) {
                let remaining_fp = self.storage.as_ref().fingerprint(upper, storage_size);
                self.encode_bound(&Bound::with_timestamp(u64::MAX), &mut full_output);
                encode_var_int_into(1, &mut full_output);
                full_output.extend_from_slice(&remaining_fp);
                break;
            }
            full_output.extend_from_slice(&range_out);
            prev_index = upper;
            prev_bound = curr_bound;
        }

        Ok(full_output)
    }

    fn split_range(&mut self, lower: usize, upper: usize, upper_bound: &Bound, out: &mut Vec<u8>) {
        let num_elems = upper.saturating_sub(lower);
        if num_elems < DOUBLE_BUCKETS {
            self.encode_bound(upper_bound, out);
            encode_var_int_into(2, out);
            encode_var_int_into(num_elems as u64, out);
            let slice = self.storage.as_ref().items.get(lower..upper).unwrap_or(&[]);
            for item in slice {
                out.extend_from_slice(&item.id.0);
            }
            return;
        }

        let items_per_bucket = num_elems / BUCKETS;
        let buckets_with_extra = num_elems % BUCKETS;
        let mut curr = lower;

        for i in 0..BUCKETS {
            let bucket_size = items_per_bucket.saturating_add(usize::from(i < buckets_with_extra));
            let our_fp = self
                .storage
                .as_ref()
                .fingerprint(curr, curr.saturating_add(bucket_size));
            curr = curr.saturating_add(bucket_size);

            let next_bound = if curr == upper {
                upper_bound.clone()
            } else {
                match (
                    self.storage.as_ref().items.get(curr.saturating_sub(1)),
                    self.storage.as_ref().items.get(curr),
                ) {
                    (Some(prev_item), Some(curr_item)) => {
                        Bound::minimal_between(prev_item, curr_item)
                    }
                    _ => upper_bound.clone(),
                }
            };

            self.encode_bound(&next_bound, out);
            encode_var_int_into(1, out);
            out.extend_from_slice(&our_fp);
        }
    }

    fn exceeded_frame_size_limit(&self, n: usize) -> bool {
        self.frame_size_limit != 0 && (n as u64) > self.frame_size_limit.saturating_sub(200)
    }

    fn decode_timestamp_in(&mut self, encoded: &mut &[u8]) -> Result<u64, Error> {
        let delta = decode_var_int(encoded)?;
        let ts = if delta == 0 {
            u64::MAX
        } else {
            self.last_timestamp_in
                .saturating_add(delta.saturating_sub(1))
        };
        self.last_timestamp_in = ts;
        Ok(ts)
    }

    fn decode_bound(&mut self, encoded: &mut &[u8]) -> Result<Bound, Error> {
        let timestamp = self.decode_timestamp_in(encoded)?;
        let len = decode_var_int(encoded)?;
        if len > ID_SIZE as u64 {
            return Err(Error::IdTooLong);
        }
        let prefix = take_bytes(encoded, len as usize)?;
        Bound::with_timestamp_and_prefix(timestamp, prefix)
    }

    fn encode_timestamp_out(&mut self, timestamp: u64, out: &mut Vec<u8>) {
        if timestamp == u64::MAX {
            self.last_timestamp_out = u64::MAX;
            encode_var_int_into(0, out);
            return;
        }
        let delta = timestamp.saturating_sub(self.last_timestamp_out);
        self.last_timestamp_out = timestamp;
        encode_var_int_into(delta.saturating_add(1), out);
    }

    fn encode_bound(&mut self, bound: &Bound, out: &mut Vec<u8>) {
        self.encode_timestamp_out(bound.timestamp, out);
        encode_var_int_into(bound.id_len as u64, out);
        out.extend_from_slice(bound.prefix());
    }
}

fn take_byte(buf: &mut &[u8]) -> Result<u8, Error> {
    let (&first, rest) = buf.split_first().ok_or(Error::ParseEndsPrematurely)?;
    *buf = rest;
    Ok(first)
}

fn take_bytes<'a>(buf: &mut &'a [u8], len: usize) -> Result<&'a [u8], Error> {
    if buf.len() < len {
        return Err(Error::ParseEndsPrematurely);
    }
    let (head, tail) = buf.split_at(len);
    *buf = tail;
    Ok(head)
}

fn decode_var_int(buf: &mut &[u8]) -> Result<u64, Error> {
    let mut res = 0u64;
    for _ in 0..10 {
        let byte = take_byte(buf)?;
        res = (res << 7) | u64::from(byte & 0x7f);
        if (byte & 0x80) == 0 {
            return Ok(res);
        }
    }
    Err(Error::ParseEndsPrematurely)
}

fn encode_var_int_into(mut n: u64, out: &mut Vec<u8>) {
    if n == 0 {
        out.push(0);
        return;
    }
    let mut tmp = [0u8; 10];
    let mut len = 0usize;
    while n > 0 {
        if let Some(slot) = tmp.get_mut(len) {
            *slot = (n & 0x7f) as u8;
        }
        len = len.saturating_add(1);
        n >>= 7;
    }
    for i in (0..len).rev() {
        let mut b = tmp.get(i).copied().unwrap_or(0);
        if i != 0 {
            b |= 0x80;
        }
        out.push(b);
    }
}
