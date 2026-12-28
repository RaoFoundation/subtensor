//! Offline removal of the GRANDPA round history that older nodes left in aux storage.
//!
//! Nodes used to store the votes of every concluded GRANDPA round under
//! `grandpa_concluded_rounds` plus the round number. Nothing reads those records.
//!
//! RocksDB can list keys, so there the records are deleted and the column compacted.
//!
//! ParityDB can neither list the keys of this column nor shrink its files. There the
//! records worth keeping are saved to a file next to the database, the column's files
//! are dropped, and the saved records are written back. The purge refuses to start
//! unless every record in the column belongs to a known key. An interrupted purge
//! leaves the saved file behind; [`ensure_not_interrupted`] then stops the node from
//! starting without its voter state, and running the purge again finishes the job.

use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Once,
        atomic::{AtomicU64, Ordering},
    },
};

use codec::{DecodeAll, Encode};
use sc_cli::{CliConfiguration, DatabaseParams, Error, Result, SharedParams};
use sc_service::DatabaseSource;

/// `sc_client_db::columns::AUX`; the same in both database backends.
const AUX_COLUMN: u8 = 8;
const CONCLUDED_ROUNDS: &[u8] = b"grandpa_concluded_rounds";
const SAVED_RECORDS_FILE: &str = "purge-grandpa-rounds.saved";
const LOCK_FILE: &str = "purge-grandpa-rounds.lock";
/// Without this record a node would start GRANDPA from scratch.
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
    b"babe_epoch_changes_version",
    b"babe_epoch_changes",
];
/// Aux keys with one record per recent slot: the key of the first slot, and the prefix.
const SLOT_KEYS: &[(&[u8], &[u8])] = &[
    (b"slot_header_start", b"slot_header_map"),
    (b"aura_pq_header_start", b"aura_pq_header_map"),
];
/// More slots than `sc_consensus_slots::aux_schema::PRUNING_BOUND` lets accumulate.
const SLOTS_AFTER_FIRST: u64 = 10_000;
/// A header that arrived late, just after a node stored its first slot, is stored under an
/// earlier slot and never pruned. This reaches back more than four months.
const SLOTS_BEFORE_FIRST: u64 = 1_000_000;
/// About four years of rounds in one voter set.
const ROUND_SEARCH_RANGE: u64 = 100_000_000;

type Record = (Vec<u8>, Vec<u8>);

/// Delete stored GRANDPA round history that nothing reads. Stop the node first.
#[derive(Debug, Clone, clap::Parser)]
pub struct PurgeGrandpaRoundsCmd {
    /// Only report what would be deleted.
    #[arg(long)]
    pub dry_run: bool,

    #[allow(missing_docs)]
    #[clap(flatten)]
    pub shared_params: SharedParams,

    #[allow(missing_docs)]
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
    pub fn run(&self, database: &DatabaseSource) -> Result<()> {
        match existing_database(database)? {
            ExistingDatabase::ParityDb(path) => purge_parity_db(&path, self.dry_run),
            ExistingDatabase::RocksDb(path) => purge_rocks_db(&path, self.dry_run),
        }
    }
}

enum ExistingDatabase {
    ParityDb(PathBuf),
    RocksDb(PathBuf),
}

/// `--database auto` picks whichever database exists, as the node does.
fn existing_database(database: &DatabaseSource) -> Result<ExistingDatabase> {
    let found = match database {
        DatabaseSource::ParityDb { path } => Some(ExistingDatabase::ParityDb(path.clone())),
        #[cfg(feature = "rocksdb")]
        DatabaseSource::RocksDb { path, .. } => Some(ExistingDatabase::RocksDb(path.clone())),
        DatabaseSource::Auto {
            paritydb_path,
            rocksdb_path,
            ..
        } => {
            if rocksdb_path.join("db_version").exists() {
                Some(ExistingDatabase::RocksDb(rocksdb_path.clone()))
            } else {
                Some(ExistingDatabase::ParityDb(paritydb_path.clone()))
            }
        }
        _ => None,
    };
    let found = found.ok_or_else(|| input("this database type is not supported"))?;
    let (ExistingDatabase::ParityDb(path) | ExistingDatabase::RocksDb(path)) = &found;
    if !path.is_dir() {
        return Err(input(format!("no database at {}", path.display())));
    }
    Ok(found)
}

/// Refuse to use a database whose purge was interrupted: its voter state is in the saved file.
///
/// Call this with the database open. Its lock keeps a purge from starting after the check.
pub fn ensure_not_interrupted(database: &DatabaseSource) -> std::result::Result<(), String> {
    let Ok(ExistingDatabase::ParityDb(path)) = existing_database(database) else {
        return Ok(());
    };
    let saved = saved_records_path(&path);
    if saved.exists() {
        return Err(format!(
            "purge-grandpa-rounds was interrupted ({} exists). Run it again to finish before \
             starting the node.",
            saved.display()
        ));
    }
    Ok(())
}

/// Tell the operator about a purge that is worth its downtime.
///
/// Runs in its own thread: opening a large RocksDB read-only takes a moment.
pub fn warn_if_worthwhile(database: &DatabaseSource) {
    const WORTHWHILE: u64 = 1_000_000_000;
    // The node starts its service twice when it falls back to another consensus.
    static ONCE: Once = Once::new();

    let Ok(database) = existing_database(database) else {
        return;
    };
    ONCE.call_once(|| {
        std::thread::spawn(move || warn_about(&database));
    });

    fn warn_about(database: &ExistingDatabase) {
        let size = match database {
            ExistingDatabase::ParityDb(path) => column_size(path),
            ExistingDatabase::RocksDb(path) => rocks_db_column_size(path),
        }
        .unwrap_or_default();
        if size >= WORTHWHILE {
            log::warn!(
                "⚠️  {} GB of old GRANDPA votes can be deleted with `purge-grandpa-rounds`. The \
                 node must be stopped, for 30 minutes or more on slow disks.",
                size / 1_000_000_000
            );
        }
    }
}

fn saved_records_path(database: &Path) -> PathBuf {
    database.with_file_name(SAVED_RECORDS_FILE)
}

fn purge_parity_db(path: &Path, dry_run: bool) -> Result<()> {
    let metadata = parity_db::Options::load_metadata(path)
        .map_err(db_error)?
        .ok_or_else(|| input(format!("no ParityDB at {}", path.display())))?;
    let mut options = parity_db::Options::with_columns(path, 0);
    options.columns = metadata.columns;
    match options.columns.get(usize::from(AUX_COLUMN)) {
        Some(column) if !column.ref_counted && !column.uniform && !column.btree_index => {}
        _ => return Err(input("unexpected database layout: aux column not found")),
    }

    // Held until the end. The database lock is released between the steps, and a second purge
    // could otherwise drop the column after this one has removed the saved file.
    let lock = File::create(path.with_file_name(LOCK_FILE))?;
    lock.try_lock()
        .map_err(|e| input(format!("another purge is running: {e}")))?;

    let saved_path = saved_records_path(path);
    let kept = if saved_path.exists() {
        println!(
            "Resuming an interrupted purge from {}.",
            saved_path.display()
        );
        if dry_run {
            return Ok(());
        }
        // The column may already hold these records, or be gone. Restoring is the same.
        let saved = fs::read(&saved_path)?;
        Vec::<Record>::decode_all(&mut &saved[..])
            .map_err(|e| input(format!("cannot read {}: {e}", saved_path.display())))?
    } else {
        // Opening replays the write-ahead log and closing flushes it, so that the
        // count below sees every record.
        drop(parity_db::Db::open(&options).map_err(db_error)?);
        let db = parity_db::Db::open(&options).map_err(db_error)?;
        let kept = records_to_keep(|key| db.get(AUX_COLUMN, key).map_err(db_error))?;
        let kept_count = kept.len() as u64;
        let mut stored = match count_index_keys(path)? {
            Some(stored) => stored,
            None => count_records(&db)?,
        };
        let found = count_rounds(&db, stored.saturating_sub(kept_count))?;
        let known = found.saturating_add(kept_count);
        if known < stored {
            // Every round was looked up, so `known` is exact. The index can still list records
            // that are gone.
            println!("The index does not match. Reading every record, this takes longer.");
            stored = count_records(&db)?;
        }
        if known < stored {
            return Err(input(format!(
                "{} records in the aux column belong to no known key. Nothing was changed.",
                stored.saturating_sub(known)
            )));
        }
        println!(
            "{found} round records to delete, {} other records to keep.",
            kept.len()
        );
        if dry_run || found == 0 {
            return Ok(());
        }
        drop(db);
        write_durably(&saved_path, &kept.encode())?;
        kept
    };

    let before = column_size(path)?;
    parity_db::Db::reset_column(&mut options, AUX_COLUMN, None).map_err(db_error)?;
    let db = parity_db::Db::open(&options).map_err(db_error)?;
    db.commit(
        kept.iter()
            .map(|(key, value)| (AUX_COLUMN, key, Some(value.clone()))),
    )
    .map_err(db_error)?;
    drop(db);

    let db = parity_db::Db::open(&options).map_err(db_error)?;
    for (key, value) in &kept {
        if db.get(AUX_COLUMN, key).map_err(db_error)?.as_ref() != Some(value) {
            return Err(input(format!(
                "a record was not restored correctly. {} still holds all of them.",
                saved_path.display()
            )));
        }
    }
    drop(db);
    let after = column_size(path)?;
    File::open(path)?.sync_all()?;
    fs::remove_file(&saved_path)?;
    sync_parent(&saved_path)?;
    println!(
        "Done. The aux column went from {} MB to {} MB.",
        before / 1_000_000,
        after / 1_000_000
    );
    Ok(())
}

/// Read every record that is not round history.
fn records_to_keep(get: impl Fn(&[u8]) -> Result<Option<Vec<u8>>>) -> Result<Vec<Record>> {
    let mut kept = Vec::new();
    for key in KNOWN_KEYS {
        if let Some(value) = get(key)? {
            kept.push((key.to_vec(), value));
        }
    }
    for required in [VOTER_STATE_KEY, AUTHORITY_SET_KEY] {
        if !kept.iter().any(|(key, _)| key == required) {
            return Err(input("the database holds no GRANDPA voter state"));
        }
    }
    for (start_key, prefix) in SLOT_KEYS {
        let Some(start) = get(start_key)? else {
            continue;
        };
        let first = u64::decode_all(&mut &start[..])
            .map_err(|e| input(format!("cannot read the first stored slot: {e}")))?;
        kept.push((start_key.to_vec(), start));
        let slots =
            first.saturating_sub(SLOTS_BEFORE_FIRST)..first.saturating_add(SLOTS_AFTER_FIRST);
        for slot in slots {
            let key = numbered_key(prefix, slot);
            if let Some(value) = get(&key)? {
                kept.push((key, value));
            }
        }
    }
    Ok(kept)
}

/// Count the keys in the index file of the aux column.
///
/// This is much faster than [`count_records`]. An entry is the part of the key that its chunk
/// does not imply, followed by the address of the record. Rewriting a record while ParityDB
/// resizes the index can leave its old entry behind, so entries with the same key in a chunk
/// count once. Two records can share these key bits too, at odds of about one in ten for a whole
/// mainnet database. The count is then one too low, which matters only if there is an unknown
/// record as well.
///
/// `None` while the index is being resized: the records are spread over two files.
fn count_index_keys(path: &Path) -> Result<Option<u64>> {
    const INDEX_HEADER: u64 = 16 * 1024;
    const INDEX_CHUNK: usize = 512;
    /// 64 entries per chunk and 256 value tables.
    const ADDRESS_BITS_BESIDES_INDEX: u32 = 6 + 8;

    let prefix = format!("index_{AUX_COLUMN:02}_");
    let mut index_files = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if let Some(bits) = entry.file_name().to_string_lossy().strip_prefix(&prefix) {
            let bits: u32 = bits
                .parse()
                .map_err(|_| input("unexpected name of the aux column index"))?;
            index_files.push((bits, entry.path()));
        }
    }
    let [(index_bits, index)] = index_files.as_slice() else {
        return Ok(None);
    };
    let address_bits = index_bits.saturating_add(ADDRESS_BITS_BESIDES_INDEX);

    let mut count = 0u64;
    let mut index = BufReader::with_capacity(1024 * 1024, File::open(index)?);
    io::copy(&mut index.by_ref().take(INDEX_HEADER), &mut io::sink())?;
    let mut chunk = [0u8; INDEX_CHUNK];
    while !index.fill_buf()?.is_empty() {
        index.read_exact(&mut chunk)?;
        let (entries, _) = chunk.as_chunks::<8>();
        let mut keys: Vec<u64> = entries
            .iter()
            .map(|entry| u64::from_le_bytes(*entry))
            .filter(|entry| *entry != 0)
            .map(|entry| entry.checked_shr(address_bits).unwrap_or_default())
            .collect();
        keys.sort_unstable();
        keys.dedup();
        count = count.saturating_add(keys.len() as u64);
    }
    Ok(Some(count))
}

/// Count the records in the aux column by reading every value, 4 KB at a time. Exact, but takes
/// most of an hour for a mainnet node.
fn count_records(db: &parity_db::Db) -> Result<u64> {
    let mut count = 0u64;
    db.iter_column_while(AUX_COLUMN, |_| {
        count = count.saturating_add(1);
        true
    })
    .map_err(db_error)?;
    Ok(count)
}

/// Count stored rounds, stopping once `expected` were found. Each lookup waits for the disk,
/// so many run at once.
fn count_rounds(db: &parity_db::Db, expected: u64) -> Result<u64> {
    const THREADS: usize = 64;
    const BLOCK: u64 = 4096;

    let next_block = AtomicU64::new(0);
    let found = AtomicU64::new(0);
    let search = || -> Result<()> {
        while found.load(Ordering::Relaxed) < expected {
            let first = next_block.fetch_add(BLOCK, Ordering::Relaxed);
            if first >= ROUND_SEARCH_RANGE {
                break;
            }
            let mut found_in_block = 0u64;
            for round in first..first.saturating_add(BLOCK) {
                let key = numbered_key(CONCLUDED_ROUNDS, round);
                if db.get_size(AUX_COLUMN, &key).map_err(db_error)?.is_some() {
                    found_in_block = found_in_block.saturating_add(1);
                }
            }
            found.fetch_add(found_in_block, Ordering::Relaxed);
        }
        Ok(())
    };
    std::thread::scope(|scope| {
        let searches: Vec<_> = (0..THREADS).map(|_| scope.spawn(search)).collect();
        searches.into_iter().try_for_each(|search| {
            search
                .join()
                .unwrap_or_else(|_| Err(input("a round lookup failed")))
        })
    })?;
    Ok(found.into_inner())
}

fn numbered_key(prefix: &[u8], number: u64) -> Vec<u8> {
    let mut key = prefix.to_vec();
    number.encode_to(&mut key);
    key
}

fn column_size(path: &Path) -> Result<u64> {
    let table = format!("table_{AUX_COLUMN:02}_");
    let index = format!("index_{AUX_COLUMN:02}_");
    let mut size = 0u64;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with(&table) || name.starts_with(&index) {
            size = size.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(size)
}

/// The file is either absent or complete, also after a power loss.
fn write_durably(path: &Path, bytes: &[u8]) -> Result<()> {
    let partial = path.with_extension("partial");
    let mut file = File::create(&partial)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&partial, path)?;
    sync_parent(path)?;
    Ok(())
}

fn sync_parent(path: &Path) -> io::Result<()> {
    match path.parent() {
        Some(parent) => File::open(parent)?.sync_all(),
        None => Ok(()),
    }
}

/// Works next to a running node: a read-only open takes no lock and writes nothing.
#[cfg(feature = "rocksdb")]
fn rocks_db_column_size(path: &Path) -> Result<u64> {
    use rocksdb_direct::{Cache, DB, Env, Options, properties::TOTAL_SST_FILES_SIZE};

    let env = Env::new().map_err(db_error)?;
    let cache = Cache::new_lru_cache(1024 * 1024);
    let (options, columns) = Options::load_latest(path, env, false, cache).map_err(db_error)?;
    let db = DB::open_cf_descriptors_read_only(&options, path, columns, false).map_err(db_error)?;
    let column = db
        .cf_handle(&format!("col{AUX_COLUMN}"))
        .ok_or_else(|| input("unexpected database layout: aux column not found"))?;
    let size = db
        .property_int_value_cf(column, TOTAL_SST_FILES_SIZE)
        .map_err(db_error)?;
    Ok(size.unwrap_or_default())
}

#[cfg(not(feature = "rocksdb"))]
fn rocks_db_column_size(_path: &Path) -> Result<u64> {
    Ok(0)
}

#[cfg(feature = "rocksdb")]
fn purge_rocks_db(path: &Path, dry_run: bool) -> Result<()> {
    use rocksdb_direct::{
        BottommostLevelCompaction, Cache, CompactOptions, DB, Direction, Env, IteratorMode,
        Options, WriteBatch,
    };

    const BATCH: usize = 10_000;
    let env = Env::new().map_err(db_error)?;
    let cache = Cache::new_lru_cache(64 * 1024 * 1024);
    // The database's own options, so that compaction writes files the way the node does.
    let (options, columns) = Options::load_latest(path, env, false, cache).map_err(db_error)?;
    let db = DB::open_cf_descriptors(&options, path, columns).map_err(db_error)?;
    let column = db
        .cf_handle(&format!("col{AUX_COLUMN}"))
        .ok_or_else(|| input("unexpected database layout: aux column not found"))?;
    if db
        .get_cf(column, VOTER_STATE_KEY)
        .map_err(db_error)?
        .is_none()
    {
        return Err(input("the database holds no GRANDPA voter state"));
    }

    let mut found = 0u64;
    let mut bytes = 0u64;
    let mut batch = WriteBatch::default();
    let from = IteratorMode::From(CONCLUDED_ROUNDS, Direction::Forward);
    for item in db.iterator_cf(column, from) {
        let (key, value) = item.map_err(db_error)?;
        if !key.starts_with(CONCLUDED_ROUNDS) {
            break;
        }
        found = found.saturating_add(1);
        bytes = bytes.saturating_add(value.len() as u64);
        if !dry_run {
            batch.delete_cf(column, &key);
            if batch.len() >= BATCH {
                db.write(std::mem::take(&mut batch)).map_err(db_error)?;
            }
        }
    }
    println!(
        "{found} round records to delete, {} MB uncompressed.",
        bytes / 1_000_000
    );
    if dry_run {
        return Ok(());
    }
    db.write(batch).map_err(db_error)?;
    db.flush_cf(column).map_err(db_error)?;
    let mut compact = CompactOptions::default();
    compact.set_bottommost_level_compaction(BottommostLevelCompaction::Force);
    db.compact_range_cf_opt(column, None::<&[u8]>, None::<&[u8]>, &compact);
    println!("Done.");
    Ok(())
}

#[cfg(not(feature = "rocksdb"))]
fn purge_rocks_db(_path: &Path, _dry_run: bool) -> Result<()> {
    Err(input("this node was built without RocksDB"))
}

fn input(message: impl Into<String>) -> Error {
    Error::Input(message.into())
}

fn db_error(error: impl std::fmt::Display) -> Error {
    Error::Input(format!("database error: {error}"))
}
