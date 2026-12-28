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
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Once,
};

use blake2::{
    Blake2bMac,
    digest::{FixedOutput, Update, consts::U32},
};
use codec::{DecodeAll, Encode};
use sc_cli::{CliConfiguration, DatabaseParams, Error, Result, SharedParams};
use sc_service::DatabaseSource;

/// `sc_client_db::columns::AUX`; the same in both database backends.
const AUX_COLUMN: u8 = 8;
const CONCLUDED_ROUNDS: &[u8] = b"grandpa_concluded_rounds";
const SAVED_RECORDS_FILE: &str = "purge-grandpa-rounds.saved";
const LOCK_FILE: &str = "purge-grandpa-rounds.lock";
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
    b"babe_epoch_changes_version",
    b"babe_epoch_changes",
];
/// Aux keys with one record per recent slot: the key of the first slot, and the prefix.
const SLOT_KEYS: &[(&[u8], &[u8])] = &[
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

/// Delete stored GRANDPA round history that nothing reads. Stop the node first.
#[derive(Debug, Clone, clap::Parser)]
pub struct PurgeGrandpaRoundsCmd {
    /// Only report what would be deleted. The node must be stopped for this too.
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
        let database = existing_database(database)
            .ok_or_else(|| input("this database type is not supported"))?;
        let (ExistingDatabase::ParityDb(path) | ExistingDatabase::RocksDb(path)) = &database;
        if !path.is_dir() {
            return Err(input(format!("no database at {}", path.display())));
        }
        match &database {
            ExistingDatabase::ParityDb(path) => purge_parity_db(path, self.dry_run),
            ExistingDatabase::RocksDb(path) => purge_rocks_db(path, self.dry_run),
        }
    }
}

enum ExistingDatabase {
    ParityDb(PathBuf),
    RocksDb(PathBuf),
}

/// The database that the node opens. Like `sc_client_db`, `--database auto` uses RocksDB if
/// there is one. RocksDB itself takes a directory without `CURRENT` for no database.
fn existing_database(database: &DatabaseSource) -> Option<ExistingDatabase> {
    match database {
        DatabaseSource::ParityDb { path } => Some(ExistingDatabase::ParityDb(path.clone())),
        #[cfg(feature = "rocksdb")]
        DatabaseSource::RocksDb { path, .. } => Some(ExistingDatabase::RocksDb(path.clone())),
        #[cfg(feature = "rocksdb")]
        DatabaseSource::Auto { rocksdb_path, .. } if rocksdb_path.join("CURRENT").exists() => {
            Some(ExistingDatabase::RocksDb(rocksdb_path.clone()))
        }
        DatabaseSource::Auto { paritydb_path, .. } => {
            Some(ExistingDatabase::ParityDb(paritydb_path.clone()))
        }
        _ => None,
    }
}

/// Refuse to use a database whose purge was interrupted: its voter state is in the saved file.
///
/// Call this with the database open. Its lock keeps a purge from starting after the check.
pub fn ensure_not_interrupted(database: &DatabaseSource) -> std::result::Result<(), String> {
    let Some(ExistingDatabase::ParityDb(path)) = existing_database(database) else {
        return Ok(());
    };
    let saved = path.join(SAVED_RECORDS_FILE);
    match saved.try_exists() {
        Ok(false) => Ok(()),
        Ok(true) => Err(format!(
            "purge-grandpa-rounds was interrupted ({} exists). Run it again to finish before \
             starting the node, and do not start an older version.",
            saved.display()
        )),
        Err(e) => Err(format!("cannot check for {}: {e}", saved.display())),
    }
}

/// Tell the operator about a purge that is worth its downtime. For RocksDB, `sc_client_db`
/// does this when it opens the database.
pub fn warn_if_worthwhile(database: &DatabaseSource) {
    const WORTHWHILE: u64 = 1_000_000_000;
    // The node starts its service twice when it falls back to another consensus.
    static ONCE: Once = Once::new();

    let Some(ExistingDatabase::ParityDb(path)) = existing_database(database) else {
        return;
    };
    let size = column_size(&path).unwrap_or_default();
    if size >= WORTHWHILE {
        ONCE.call_once(|| {
            log::warn!(
                "⚠️  {} GB of old GRANDPA votes can be deleted with `purge-grandpa-rounds` while the \
                 node is stopped.",
                size / 1_000_000_000
            )
        });
    }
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

    // Held until the end: the database lock is released between the steps.
    let lock = File::create(path.join(LOCK_FILE))?;
    lock.try_lock()
        .map_err(|e| input(format!("another purge is running: {e}")))?;

    // Opening replays the write-ahead log and closing flushes it, so that the index files are
    // complete.
    drop(parity_db::Db::open(&options).map_err(db_error)?);
    let mut index = AuxIndex::load(path, metadata.salt)?;
    let db = parity_db::Db::open(&options).map_err(db_error)?;

    let saved_path = path.join(SAVED_RECORDS_FILE);
    let interrupted = saved_path.try_exists()?;
    let dropped = db
        .get(AUX_COLUMN, VOTER_STATE_KEY)
        .map_err(db_error)?
        .is_none();
    let kept = if interrupted && dropped {
        println!("Resuming an interrupted purge.");
        if dry_run {
            return Ok(());
        }
        let saved = fs::read(&saved_path)?;
        let saved = Vec::<Record>::decode_all(&mut &saved[..])
            .map_err(|e| input(format!("cannot read {}: {e}", saved_path.display())))?;
        require_voter_state(&saved)?;
        saved
    } else {
        let (kept, rounds) = identify_records(&db, &mut index)?;
        require_voter_state(&kept)?;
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
        // Before the database is unlocked, so that no node can start and miss it.
        write_durably(&saved_path, &kept.encode())?;
        kept
    };
    db.commit([(AUX_COLUMN, VOTER_STATE_KEY, None::<Vec<u8>>)])
        .map_err(db_error)?;
    drop(db);

    let before = column_size(path)?;
    drop_aux_column(path, &mut options)?;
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
            return Err(input(
                "a record was not restored correctly. Run this again.",
            ));
        }
    }
    sync_directory(path)?;
    fs::remove_file(&saved_path)?;
    sync_directory(path)?;
    println!(
        "Done. The aux column went from {} MB to {} MB.",
        before / 1_000_000,
        column_size(path)? / 1_000_000
    );
    Ok(())
}

fn require_voter_state(records: &[Record]) -> Result<()> {
    for required in [VOTER_STATE_KEY, AUTHORITY_SET_KEY] {
        if !records.iter().any(|(key, _)| key == required) {
            return Err(input("no GRANDPA voter state found. Nothing was changed."));
        }
    }
    Ok(())
}

/// Delete the files of the aux column. The index goes first: it must not point to missing tables.
fn drop_aux_column(path: &Path, options: &mut parity_db::Options) -> Result<()> {
    // ParityDB's own lock file.
    let lock = File::options()
        .read(true)
        .write(true)
        .open(path.join("lock"))?;
    lock.try_lock()
        .map_err(|e| input(format!("the database is in use: {e}")))?;
    for (_, index) in index_files(path)? {
        fs::remove_file(index)?;
    }
    sync_directory(path)?;
    drop(lock);
    parity_db::Db::reset_column(options, AUX_COLUMN, None).map_err(db_error)
}

/// Read all records worth keeping and count the round records.
///
/// Refuses unless every index entry belongs to one of these.
fn identify_records(db: &parity_db::Db, index: &mut AuxIndex) -> Result<(Vec<Record>, u64)> {
    let mut kept = Vec::new();
    let mut keep = |index: &mut AuxIndex, key: Vec<u8>| -> Result<()> {
        if index.take(&key)?
            && let Some(value) = db.get(AUX_COLUMN, &key).map_err(db_error)?
        {
            kept.push((key, value));
        }
        Ok(())
    };
    for key in KNOWN_KEYS {
        keep(index, key.to_vec())?;
    }
    let mut old_slots = Vec::new();
    for (start_key, prefix) in SLOT_KEYS {
        if let Some(start) = db.get(AUX_COLUMN, start_key).map_err(db_error)? {
            let first = u64::decode_all(&mut &start[..])
                .map_err(|e| input(format!("cannot read the first stored slot: {e}")))?;
            keep(index, start_key.to_vec())?;
            let recent = first.saturating_sub(RECENT_SLOTS);
            for slot in recent..first.saturating_add(RECENT_SLOTS) {
                keep(index, numbered_key(prefix, slot))?;
            }
            old_slots.push((prefix, first.saturating_sub(OLD_SLOTS)..recent));
        }
    }
    let mut rounds = 0u64;
    for round in 0..ROUNDS {
        if index.is_empty() {
            break;
        }
        if index.take(&numbered_key(CONCLUDED_ROUNDS, round))? {
            rounds = rounds.saturating_add(1);
        }
    }
    for (prefix, slots) in old_slots {
        for slot in slots.rev() {
            if index.is_empty() {
                break;
            }
            keep(index, numbered_key(prefix, slot))?;
        }
    }
    if !index.is_empty() {
        // The index can list a record that is gone. Reading every value settles it.
        println!("The index has unknown entries. Reading every record, this takes longer.");
        let known = rounds.saturating_add(kept.len() as u64);
        let mut stored = 0u64;
        db.iter_column_while(AUX_COLUMN, |_| {
            stored = stored.saturating_add(1);
            true
        })
        .map_err(db_error)?;
        if stored != known {
            return Err(input(format!(
                "the aux column holds {stored} records, but only {known} belong to a known key. \
                 Nothing was changed."
            )));
        }
    }
    Ok((kept, rounds))
}

/// The index of the aux column, to find out which keys it holds without reading values.
///
/// ParityDB hashes a key with the salt of the database. The first bits of the hash select a
/// chunk of 64 entries. An entry is the next bits of the hash followed by the address of the
/// value, and zero if unused. Two keys share these bits (50 of them) with a chance of about one
/// in 10^15, so an unknown key does not pass for a known one.
struct AuxIndex {
    salt: [u8; 32],
    /// The number of bits that select the chunk, and all entries. There are two of these while
    /// ParityDB resizes the index.
    tables: Vec<(u32, Vec<u64>)>,
    /// Entries that no key has matched yet.
    unmatched: u64,
}

impl AuxIndex {
    const CHUNK_ENTRIES: usize = 64;

    fn load(path: &Path, salt: [u8; 32]) -> Result<Self> {
        const HEADER: usize = 16 * 1024;

        let mut tables = Vec::new();
        let mut unmatched = 0u64;
        for (bits, file) in index_files(path)? {
            let bytes = fs::read(&file)?;
            let (entries, _) = bytes.get(HEADER..).unwrap_or_default().as_chunks::<8>();
            let entries: Vec<_> = entries.iter().map(|e| u64::from_le_bytes(*e)).collect();
            let chunks = 1usize.checked_shl(bits).unwrap_or_default();
            if !(1..=40).contains(&bits)
                || entries.len() != chunks.saturating_mul(Self::CHUNK_ENTRIES)
            {
                return Err(input(format!("unexpected size of {}", file.display())));
            }
            let used = entries.iter().filter(|entry| **entry != 0).count();
            unmatched = unmatched.saturating_add(used as u64);
            tables.push((bits, entries));
        }
        Ok(Self {
            salt,
            tables,
            unmatched,
        })
    }

    fn is_empty(&self) -> bool {
        self.unmatched == 0
    }

    /// Remove the entries of `key`. There can be more than one: a record that is rewritten while
    /// ParityDB resizes the index can leave its old entry behind.
    #[allow(clippy::arithmetic_side_effects)] // `load` checked that `bits` is from 1 to 40.
    fn take(&mut self, key: &[u8]) -> Result<bool> {
        let mut hash = Blake2bMac::<U32>::new_with_salt_and_personal(&self.salt, &[], &[])
            .map_err(db_error)?;
        hash.update(key);
        let [a, b, c, d, e, f, g, h, ..]: [u8; 32] = hash.finalize_fixed().into();
        let hash = u64::from_be_bytes([a, b, c, d, e, f, g, h]);

        let mut found = false;
        for (bits, entries) in &mut self.tables {
            let first = (hash >> (64 - *bits)) as usize * Self::CHUNK_ENTRIES;
            // Besides the chunk, an address holds 6 bits for the entry and 8 for the table.
            let address_bits = *bits + 6 + 8;
            let expected = (hash << *bits) >> address_bits;
            let chunk = entries.iter_mut().skip(first).take(Self::CHUNK_ENTRIES);
            for entry in chunk {
                if *entry != 0 && *entry >> address_bits == expected {
                    *entry = 0;
                    self.unmatched -= 1;
                    found = true;
                }
            }
        }
        Ok(found)
    }
}

/// The index files of the aux column with their size in bits, `index_08_18` for example.
fn index_files(path: &Path) -> Result<Vec<(u32, PathBuf)>> {
    let prefix = format!("index_{AUX_COLUMN:02}_");
    let mut files = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        if let Some(bits) = entry.file_name().to_string_lossy().strip_prefix(&prefix) {
            let bits = bits
                .parse()
                .map_err(|_| input("unexpected name of an aux column index file"))?;
            files.push((bits, entry.path()));
        }
    }
    Ok(files)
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
    if let Some(directory) = path.parent() {
        sync_directory(directory)?;
    }
    Ok(())
}

fn sync_directory(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(feature = "rocksdb")]
fn purge_rocks_db(path: &Path, dry_run: bool) -> Result<()> {
    use rocksdb_direct::{
        BottommostLevelCompaction, Cache, CompactOptions, DB, Direction, Env, IteratorMode,
        Options, properties::TOTAL_SST_FILES_SIZE,
    };

    /// The first key after all keys that start with [`CONCLUDED_ROUNDS`].
    const END: &[u8] = b"grandpa_concluded_roundt";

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
    let megabytes = || -> Result<u64> {
        let size = db
            .property_int_value_cf(column, TOTAL_SST_FILES_SIZE)
            .map_err(db_error)?;
        Ok(size.unwrap_or_default() / 1_000_000)
    };

    let before = megabytes()?;
    if dry_run {
        println!("The aux column has {before} MB, almost all of it round records if it is large.");
        return Ok(());
    }
    // First the files that hold nothing else, without reading them, then the rest.
    db.delete_file_in_range_cf(column, CONCLUDED_ROUNDS, END)
        .map_err(db_error)?;
    db.delete_range_cf(column, CONCLUDED_ROUNDS, END)
        .map_err(db_error)?;
    let mut compact = CompactOptions::default();
    compact.set_bottommost_level_compaction(BottommostLevelCompaction::Force);
    db.compact_range_cf_opt(column, Some(CONCLUDED_ROUNDS), Some(END), &compact);

    let from = IteratorMode::From(CONCLUDED_ROUNDS, Direction::Forward);
    if let Some(next) = db.iterator_cf(column, from).next()
        && next.map_err(db_error)?.0.starts_with(CONCLUDED_ROUNDS)
    {
        return Err(input("round records are left. Run this again."));
    }
    // RocksDB does not report whether the compaction worked, but the sizes show it.
    println!(
        "Done. The aux column went from {before} MB to {} MB.",
        megabytes()?
    );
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
