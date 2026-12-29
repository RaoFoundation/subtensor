//! Offline removal of the GRANDPA round history that older nodes left in aux storage.
//!
//! Nodes used to store the votes of every concluded GRANDPA round under
//! `grandpa_concluded_rounds` plus the round number. Nothing reads those records.
//!
//! RocksDB sorts its keys, so there the records are deleted as one range.
//!
//! ParityDB can neither list the keys of this column nor shrink its files. There the
//! records worth keeping are saved to a file, the files of the column are dropped, and the
//! saved records are written back. The purge refuses to start unless every entry in the
//! column's index belongs to a known key.
//!
//! An interrupted ParityDB purge is always safe to run again:
//! - The saved file appears while the database is still locked, so a node that opens the
//!   database later sees it, and [`ensure_not_interrupted`] stops that node.
//! - The voter state is deleted first, and comes back last, in one commit with all saved
//!   records. So a column with a voter state is either untouched or restored, and what it holds
//!   counts more than the saved file.

use std::{
    collections::HashSet,
    fs::{self, File},
    io::Write,
    path::Path,
};

use blake2::{
    Blake2bMac,
    digest::{FixedOutput, Update, consts::U32},
};
use codec::{DecodeAll, Encode};
use sc_cli::{CliConfiguration, DatabaseParams, SharedParams};
use sc_service::DatabaseSource;

/// `sc_client_db::columns::AUX`; the same in both database backends.
const AUX_COLUMN: u8 = 8;
/// ParityDB names the files of the aux column `index_08_18` or `table_08_00`, for example.
const INDEX_FILES: &str = "index_08_";
const TABLE_FILES: &str = "table_08_";
const SAVED_RECORDS_FILE: &str = "purge-grandpa-rounds.saved";

const CONCLUDED_ROUNDS: &[u8] = b"grandpa_concluded_rounds";
/// Without these records a node would start GRANDPA from scratch.
const VOTER_STATE_KEY: &[u8] = b"grandpa_completed_round";
const AUTHORITY_SET_KEY: &[u8] = b"grandpa_voters";
/// Single-record aux keys of the consensus clients.
const KNOWN_KEYS: &[&[u8]] = &[
    VOTER_STATE_KEY,
    AUTHORITY_SET_KEY,
    b"grandpa_schema_version",
    b"grandpa_legacy_signed_rounds",
    b"grandpa_best_justification",
    b"grandpa_pq_recovery_frontier_v1",
    b"grandpa_pq_warp_floor_v1",
    b"grandpa_pq_activation_set_id_v1",
    b"grandpa_pq_missing_justifications_v1",
    b"grandpa_warp_sync_authority_set",
    b"babe_epoch_changes_version",
    b"babe_epoch_changes",
    b"slot_header_start",
    b"aura_pq_header_start",
];
/// Aux keys with one record per recent slot: the key of the first slot, and the prefix.
const SLOT_KEYS: [(&[u8], &[u8]); 2] = [
    (b"slot_header_start", b"slot_header_map"),
    (b"aura_pq_header_start", b"aura_pq_header_map"),
];
/// More slots than `sc_consensus_slots::aux_schema::PRUNING_BOUND` lets accumulate.
const RECENT_SLOTS: u64 = 10_000;
/// A header that arrives late can be stored under a slot before the first one, and is then
/// never pruned. This reaches back more than five years.
const OLD_SLOTS: u64 = 15_000_000;
/// About four years of rounds in one voter set.
const ROUNDS: u64 = 100_000_000;

type Record = (Vec<u8>, Vec<u8>);
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// Delete stored GRANDPA round history that nothing reads. Stop the node first.
#[derive(Debug, Clone, clap::Parser)]
pub struct PurgeGrandpaRoundsCmd {
    /// Only report what would be deleted. The node must be stopped for this too.
    #[arg(long)]
    pub dry_run: bool,

    #[clap(flatten)]
    pub shared_params: SharedParams,

    #[clap(flatten)]
    pub database_params: DatabaseParams,
}

impl CliConfiguration for PurgeGrandpaRoundsCmd {
    fn shared_params(&self) -> &SharedParams {
        &self.shared_params
    }

    fn database_params(&self) -> Option<&DatabaseParams> {
        Some(&self.database_params)
    }
}

impl PurgeGrandpaRoundsCmd {
    pub fn run(&self, database: &DatabaseSource) -> sc_cli::Result<()> {
        match database {
            DatabaseSource::RocksDb { path, .. } => purge_rocks_db(path, self.dry_run),
            // Like the node, use RocksDB if there is one. RocksDB itself takes a directory
            // without `CURRENT` for no database.
            DatabaseSource::Auto { rocksdb_path, .. } if rocksdb_path.join("CURRENT").exists() => {
                purge_rocks_db(rocksdb_path, self.dry_run)
            }
            DatabaseSource::ParityDb { path }
            | DatabaseSource::Auto {
                paritydb_path: path,
                ..
            } => purge_parity_db(path, self.dry_run),
            DatabaseSource::Custom { .. } => Err("this database type is not supported".into()),
        }
        .map_err(|e| sc_cli::Error::Input(e.to_string()))
    }
}

/// Refuse to use a database whose purge was interrupted: its voter state is in the saved file.
///
/// Call this with the database open. Its lock keeps a purge from starting after the check.
pub fn ensure_not_interrupted(database: &DatabaseSource) -> std::result::Result<(), String> {
    match database {
        DatabaseSource::ParityDb { path }
        | DatabaseSource::Auto {
            paritydb_path: path,
            ..
        } if path.join(SAVED_RECORDS_FILE).exists() => Err(format!(
            "purge-grandpa-rounds was interrupted ({SAVED_RECORDS_FILE} exists in {}). Run it \
             again to finish before starting the node, and do not start an older version.",
            path.display()
        )),
        _ => Ok(()),
    }
}

fn purge_parity_db(path: &Path, dry_run: bool) -> Result<()> {
    let metadata = parity_db::Options::load_metadata(path)?
        .ok_or_else(|| format!("no database at {}", path.display()))?;
    let mut options = parity_db::Options::with_columns(path, 0);
    options.columns = metadata.columns;

    // Keeps other purges out until the end: ParityDB's own lock is released between the steps.
    let directory = File::open(path)?;
    directory
        .try_lock()
        .map_err(|e| format!("another purge is running: {e}"))?;

    let db = parity_db::Db::open(&options)?;
    let saved_path = path.join(SAVED_RECORDS_FILE);
    let interrupted = saved_path.try_exists()?;
    let kept = if interrupted && db.get(AUX_COLUMN, VOTER_STATE_KEY)?.is_none() {
        println!("Resuming an interrupted purge.");
        if dry_run {
            return Ok(());
        }
        Vec::<Record>::decode_all(&mut &fs::read(&saved_path)?[..])?
    } else {
        let (kept, rounds) = identify_records(&db, path, &metadata.salt)?;
        println!(
            "{rounds} round records to delete, {} other records to keep.",
            kept.len()
        );
        if dry_run {
            return Ok(());
        }
        if rounds == 0 {
            if interrupted {
                fs::remove_file(&saved_path)?;
            }
            return Ok(());
        }
        // Before the database is unlocked, so that no node can start and miss it. The file is
        // complete before the voter state is deleted, and is not read earlier than that.
        let mut saved = File::create(&saved_path)?;
        saved.write_all(&kept.encode())?;
        saved.sync_all()?;
        directory.sync_all()?;
        kept
    };
    db.commit([(AUX_COLUMN, VOTER_STATE_KEY, None::<Vec<u8>>)])?;
    drop(db);

    // The index goes first: a stale entry must not point to a missing table.
    let lock = File::open(path.join("lock"))?;
    lock.try_lock()
        .map_err(|e| format!("the database is in use: {e}"))?;
    let mut deleted = 0u64;
    for name in aux_files(path)? {
        let file = path.join(&name);
        deleted = deleted.saturating_add(file.metadata()?.len());
        if name.starts_with(INDEX_FILES) {
            fs::remove_file(file)?;
        }
    }
    directory.sync_all()?;
    drop(lock);
    parity_db::Db::reset_column(&mut options, AUX_COLUMN, None)?;
    directory.sync_all()?;

    let db = parity_db::Db::open(&options)?;
    db.commit(
        kept.iter()
            .map(|(key, value)| (AUX_COLUMN, key, Some(value.clone()))),
    )?;
    drop(db);

    // Closing the database does not report errors, so read everything back.
    let db = parity_db::Db::open(&options)?;
    for (key, value) in &kept {
        if db.get(AUX_COLUMN, key)?.as_ref() != Some(value) {
            return Err("a record was not restored correctly. Run this again.".into());
        }
    }
    directory.sync_all()?;
    fs::remove_file(&saved_path)?;
    directory.sync_all()?;
    println!("Done. Deleted {} MB of files.", deleted / 1_000_000);
    Ok(())
}

/// Read all records worth keeping and count the round records.
///
/// Refuses unless every index entry belongs to one of these.
fn identify_records(
    db: &parity_db::Db,
    path: &Path,
    salt: &[u8; 32],
) -> Result<(Vec<Record>, u64)> {
    // The search stops once every stored key is found. Old slots come last, because there are
    // hardly ever any.
    let mut numbered = vec![(CONCLUDED_ROUNDS, 0..ROUNDS)];
    for (start_key, prefix) in SLOT_KEYS {
        let first = match db.get(AUX_COLUMN, start_key)? {
            Some(first) => u64::decode_all(&mut &first[..])?,
            None => continue,
        };
        let recent = first.saturating_sub(RECENT_SLOTS);
        numbered.insert(0, (prefix, recent..first.saturating_add(RECENT_SLOTS)));
        numbered.push((prefix, first.saturating_sub(OLD_SLOTS)..recent));
    }
    let numbered = numbered.into_iter().flat_map(|(prefix, numbers)| {
        numbers.map(move |number| [prefix, &number.to_le_bytes()].concat())
    });

    let mut stored = stored_keys(path)?;
    let mut kept = Vec::new();
    let mut rounds = 0u64;
    for key in KNOWN_KEYS.iter().map(|key| key.to_vec()).chain(numbered) {
        if stored.is_empty() {
            break;
        }
        if !stored.remove(&key_bits(&key, salt)?) {
            continue;
        }
        if key.starts_with(CONCLUDED_ROUNDS) {
            rounds = rounds.saturating_add(1);
        } else if let Some(value) = db.get(AUX_COLUMN, &key)? {
            kept.push((key, value));
        }
    }
    if !stored.is_empty() {
        return Err(format!(
            "the aux column has {} unknown keys. Nothing was changed.",
            stored.len()
        )
        .into());
    }
    for required in [VOTER_STATE_KEY, AUTHORITY_SET_KEY] {
        if !kept.iter().any(|(key, _)| key == required) {
            return Err("no GRANDPA voter state found. Nothing was changed.".into());
        }
    }
    Ok((kept, rounds))
}

/// How much of a key's hash the index of a ParityDB column holds. Two keys share these bits with
/// a chance of about one in 10^15, so an unknown key does not pass for a known one.
const KEY_BITS: u32 = 50;

/// The [`key_bits`] of all keys in the aux column, from its index and without reading values.
///
/// The file `index_08_18` has 2^18 chunks of 64 entries. The first 18 bits of the hash select the
/// chunk. An entry is the rest of the [`KEY_BITS`] followed by the address of the value, and zero
/// if unused.
///
/// A key can have several entries: there are two index files while ParityDB resizes the index,
/// and a record that is rewritten during that time can leave its old entry behind.
#[allow(clippy::arithmetic_side_effects)] // A file of the checked length has fewer than 50 bits.
fn stored_keys(path: &Path) -> Result<HashSet<u64>> {
    const HEADER: usize = 16 * 1024;
    const CHUNK_ENTRIES: usize = 64;

    let mut keys = HashSet::new();
    for name in aux_files(path)? {
        let Some(bits) = name.strip_prefix(INDEX_FILES) else {
            continue;
        };
        let bits: u32 = bits.parse()?;
        let file = fs::read(path.join(&name))?;
        let (entries, _) = file.get(HEADER..).unwrap_or_default().as_chunks::<8>();
        if CHUNK_ENTRIES.checked_shl(bits) != Some(entries.len()) {
            return Err(format!("unexpected size of {name}").into());
        }
        for (position, entry) in entries.iter().enumerate() {
            let entry = u64::from_le_bytes(*entry);
            if entry != 0 {
                let chunk = (position / CHUNK_ENTRIES) as u64;
                let rest = entry >> (u64::BITS - KEY_BITS + bits);
                keys.insert(chunk << (KEY_BITS - bits) | rest);
            }
        }
    }
    Ok(keys)
}

/// The first [`KEY_BITS`] of the hash that ParityDB uses for a key.
fn key_bits(key: &[u8], salt: &[u8; 32]) -> Result<u64> {
    let mut hash = Blake2bMac::<U32>::new_with_salt_and_personal(salt, &[], &[])?;
    hash.update(key);
    let hash = hash.finalize_fixed();
    let first = hash.iter().take(8);
    let first = first.fold(0u64, |bits, byte| bits << 8 | u64::from(*byte));
    Ok(first >> (u64::BITS - KEY_BITS))
}

/// The names of the aux column's files, the older index first.
fn aux_files(path: &Path) -> Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(path)? {
        let name = entry?.file_name().to_string_lossy().into_owned();
        if name.starts_with(INDEX_FILES) || name.starts_with(TABLE_FILES) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}

fn purge_rocks_db(path: &Path, dry_run: bool) -> Result<()> {
    use rocksdb::{
        BottommostLevelCompaction, Cache, CompactOptions, DB, Env, Options,
        properties::TOTAL_SST_FILES_SIZE,
    };

    /// The first key after all keys that start with [`CONCLUDED_ROUNDS`].
    const END: &[u8] = b"grandpa_concluded_roundt";

    let cache = Cache::new_lru_cache(64 * 1024 * 1024);
    // The database's own options, so that compaction writes files the way the node does.
    let (options, columns) = Options::load_latest(path, Env::new()?, false, cache)?;
    let db = DB::open_cf_descriptors(&options, path, columns)?;
    let column = db
        .cf_handle(&format!("col{AUX_COLUMN}"))
        .ok_or("unexpected database layout: aux column not found")?;
    let megabytes = || -> Result<u64> {
        let size = db.property_int_value_cf(column, TOTAL_SST_FILES_SIZE)?;
        Ok(size.unwrap_or_default() / 1_000_000)
    };

    let before = megabytes()?;
    if dry_run {
        println!("The aux column has {before} MB, almost all of it round records if it is large.");
        return Ok(());
    }
    // First the files that hold nothing else, without reading them, then the rest.
    db.delete_file_in_range_cf(column, CONCLUDED_ROUNDS, END)?;
    db.delete_range_cf(column, CONCLUDED_ROUNDS, END)?;
    let mut compact = CompactOptions::default();
    compact.set_bottommost_level_compaction(BottommostLevelCompaction::Force);
    db.compact_range_cf_opt(column, Some(CONCLUDED_ROUNDS), Some(END), &compact);
    // RocksDB does not report whether the compaction worked, but the sizes show it.
    println!(
        "Done. The aux column went from {before} MB to {} MB.",
        megabytes()?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warp_sync_authority_set_is_a_known_single_key() {
        assert!(KNOWN_KEYS.contains(&b"grandpa_warp_sync_authority_set".as_slice()));
    }
}
