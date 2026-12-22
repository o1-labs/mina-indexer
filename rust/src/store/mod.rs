//! This module contains the implementations of all store traits for the
//! [IndexerStore]

// traits
pub mod column_families;
pub mod database;
pub mod fixed_keys;
pub mod skipped_blocks;
pub mod source_tip;
pub mod username;
pub mod version;
pub mod zkapp;

// impls
pub mod best_ledger_store_impl;
pub mod block_store_impl;
pub mod canonicity_store_impl;
pub mod chain_store_impl;
pub mod column_families_impl;
pub mod event_store_impl;
pub mod internal_command_store_impl;
pub mod snark_store_impl;
pub mod staged_ledger_store_impl;
pub mod staking_ledger_store_impl;
pub mod user_command_store_impl;
pub mod username_store_impl;
pub mod version_store_impl;
pub mod zkapp_store_impl;

use self::{
    database::Database, fixed_keys::FixedKeys, skipped_blocks::SkippedBlocks, source_tip::SourceTip,
};
use crate::base::username::off_chain::OffChainUsernames;
use anyhow::{anyhow, bail, Context};
use log::{debug, info};
use serde::{Deserialize, Serialize};
use speedb::{ColumnFamilyDescriptor, DBCompressionType};
use std::{
    fs::{self, read_dir, File},
    io::{self, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};
use version::{IndexerStoreVersion, VersionStore};

pub(crate) type Result<T> = anyhow::Result<T>;

#[derive(Debug)]
pub struct IndexerStore {
    pub db_path: PathBuf,
    pub database: Database,
    pub is_primary: bool,

    /// Blocks the indexer skipped, loaded from the database when the store
    /// opens (see [skipped_blocks])
    pub skipped_blocks: SkippedBlocks,

    /// The newest block the block source holds, as the block fetcher last
    /// listed it (see [source_tip])
    pub source_tip: SourceTip,
}

#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct DbUpdate<T> {
    pub apply: Vec<T>,
    pub unapply: Vec<T>,
}

impl IndexerStore {
    /// Add the corresponding CF helper to [ColumnFamilyHelpers]
    /// & modify [IndexerStoreVersion] as needed!
    const COLUMN_FAMILIES: [&'static str; 181] = [
        //////////////////////
        // Blocks store CFs //
        //////////////////////
        "blocks",
        "blocks-state-hash",
        "blocks-version",
        "blocks-at-length",
        "blocks-at-slot",
        "blocks-height",
        "blocks-global-slot",
        "blocks-parent-hash",
        "blocks-date-time",
        "blocks-epoch",
        "blocks-genesis-hash",
        "blocks-total-supply",
        "blocks-height-to-slots",
        "blocks-slot-to-heights",
        "blocks-height-sort",
        "blocks-global-slot-sort",
        "blocks-comparison",
        "blocks-coinbase-receiver",
        "blocks-creator",
        "block-creator-height-sort",
        "block-creator-slot-sort",
        "coinbase-receiver-height-sort",
        "coinbase-receiver-slot-sort",
        "block-epoch-slots-produced",
        "block-pk-epoch-slots-produced",
        "blocks-pk-count",
        "blocks-tokens-used",
        //////////////////////////
        // Canonicity store CFs //
        //////////////////////////
        "canonicity-length",
        "canonicity-slot",
        ////////////////////////////
        // User command store CFs //
        ////////////////////////////
        "user-commands",
        "user-commands-pk",
        "user-commands-pk-num",
        "user-commands-block",
        "user-commands-block-order",
        "user-commands-num-blocks",
        "user-commands-to-global-slot",
        "user-commands-to-block-height",
        "user-commands-slot-sort",
        "user-commands-height-sort",
        "user-commands-state-hashes",
        "user-commands-per-token-slot-sort",
        "user-commands-per-token-height-sort",
        // sorting user commands by sender/receiver
        "txn-from-slot-sort",
        "txn-from-height-sort",
        "txn-to-slot-sort",
        "txn-to-height-sort",
        // zkapp commands
        "zkapp-commands",
        "zkapp-commands-pk",
        "zkapp-commands-pk-num",
        "zkapp-commands-slot-sort",
        "zkapp-commands-height-sort",
        /////////////////////
        // Zkapp store CFs //
        /////////////////////
        "zkapp-state",
        "zkapp-state-num",
        "zkapp-permissions",
        "zkapp-permissions-num",
        "zkapp-verification-key",
        "zkapp-verification-key-num",
        "zkapp-verification-key-history",
        "zkapp-uri",
        "zkapp-uri-num",
        "zkapp-token-symbol",
        "zkapp-token-symbol-num",
        "zkapp-timing",
        "zkapp-timing-num",
        // actions
        "zkapp-actions",
        "zkapp-actions-pk-num",
        // events
        "zkapp-events",
        "zkapp-events-pk-num",
        // tokens
        "zkapp-tokens",
        "zkapp-tokens-supply-sort",
        "zkapp-tokens-at-index",
        "zkapp-tokens-index",
        "zkapp-tokens-supply",
        "zkapp-tokens-owner",
        "zkapp-tokens-symbol",
        "zkapp-tokens-holder",
        "zkapp-tokens-holder-index",
        "zkapp-tokens-holder-count",
        "zkapp-tokens-pk",
        "zkapp-tokens-pk-num",
        "zkapp-tokens-pk-index",
        "zkapp-tokens-txns-num",
        "zkapp-tokens-historical-diffs",
        "zkapp-tokens-historical-diffs-num",
        "zkapp-tokens-historical-pk-diffs",
        "zkapp-tokens-historical-pk-diffs-num",
        "zkapp-tokens-historical-owners",
        "zkapp-tokens-historical-owners-num",
        "zkapp-tokens-historical-symbol",
        "zkapp-tokens-historical-symbol-num",
        "zkapp-tokens-historical-supply",
        "zkapp-tokens-historical-supply-num",
        ////////////////////////////////
        // Internal command store CFs //
        ////////////////////////////////
        "internal-commands",
        "internal-commands-block-num",
        "internal-commands-global-slot-sort",
        "internal-commands-block-height-sort",
        "internal-commands-pk",
        "internal-commands-pk-num",
        "internal-commands-pk-global-slot-sort",
        "internal-commands-pk-block-height-sort",
        /////////////////////
        // SNARK store CFs //
        /////////////////////
        "snarks",
        "snarks-prover",
        "snark-prover-fees",
        "snark-prover-fees-epoch",
        "snark-prover-fees-historical",
        "snark-prover-fees-epoch-historical",
        "snark-prover-total-fees-sort",
        "snark-prover-total-fees-epoch-sort",
        "snark-prover-max-fee",
        "snark-prover-max-fee-epoch",
        "snark-prover-max-fee-sort",
        "snark-prover-max-fee-epoch-sort",
        "snark-prover-min-fee",
        "snark-prover-min-fee-epoch",
        "snark-prover-min-fee-sort",
        "snark-prover-min-fee-epoch-sort",
        "snark-prover-block-height-sort",
        "snark-prover-global-slot-sort",
        "snark-work-fees-block-height-sort",
        "snark-work-fees-global-slot-sort",
        /////////////////////
        // Event store CFs //
        /////////////////////
        "events",
        ///////////////////////////
        // Best ledger store CFs //
        ///////////////////////////
        "best-ledger-accounts",
        "best-ledger-account-balance-sort",
        "best-ledger-account-num-delegations",
        "best-ledger-account-delegations",
        "zkapp-best-ledger-accounts",
        "zkapp-best-ledger-account-balance-sort",
        /////////////////////////////
        // Staged ledger store CFs //
        /////////////////////////////
        "staged-ledger-accounts",
        "staged-ledger-account-balance-sort",
        "staged-ledger-account-num-delegations",
        "staged-ledger-account-delegations",
        "staged-ledger-hash-to-block",
        "staged-ledger-persisted",
        "staged-ledger-accounts-min-block",
        "blocks-ledger-diff",
        "blocks-staged-ledger-hash",
        //////////////////////////////
        // Staking ledger store CFs //
        //////////////////////////////
        "staking-ledger-accounts",
        "staking-ledger-delegations",
        "staking-ledger-persisted",
        "staking-ledger-epoch-to-hash",
        "staking-ledger-hash-to-epoch",
        "staking-ledger-genesis-hash",
        "staking-ledger-total-currency",
        "staking-ledger-balance-sort",
        "staking-ledger-stake-sort",
        "staking-ledger-accounts-count-epoch",
        /////////////////////
        // Chain store CFs //
        /////////////////////
        "chain-id-to-network",
        ////////////////////////
        // Username store CFs //
        ////////////////////////
        "username",
        "username-num",
        "username-block",
        "username-pk",
        // block counts
        "block-production-pk-epoch",
        "block-production-pk-canonical-epoch",
        "block-production-pk-canonical-epoch-sort",
        "block-production-pk-supercharged-epoch",
        "block-production-pk-total",
        "block-production-pk-canonical-total",
        "block-production-pk-supercharged-total",
        "block-production-epoch",
        "block-production-canonical-epoch",
        "block-production-supercharged-epoch",
        "block-snark-counts",
        "block-user-command-counts",
        "block-zkapp-command-counts",
        "block-internal-command-counts",
        // slot counts
        "block-epoch-slots-produced-count",
        "block-pk-epoch-slots-produced-count",
        "block-pk-epoch-slots-produced-count-sort",
        // user command counts
        "user-commands-epoch",
        "user-commands-pk-epoch",
        "user-commands-pk-total",
        "zkapp-commands-epoch",
        "zkapp-commands-pk-epoch",
        "zkapp-commands-pk-total",
        // internal command counts
        "internal-commands-epoch",
        "internal-commands-pk-epoch",
        "internal-commands-pk-total",
        // SNARK counts
        "snarks-epoch",
        "snarks-pk-epoch",
        "snarks-pk-total",
        "snarks-prover-num",
    ];

    /// Creates a new _primary_ indexer store
    pub fn new(path: &Path, creation: bool) -> Result<Self> {
        let mut cf_opts = speedb::Options::default();
        cf_opts.set_write_buffer_size(256 * 1024 * 1024); // 256MB
        cf_opts.set_max_write_buffer_number(16); // 256Mb * 16 ~= 4GB
        cf_opts.set_max_background_jobs(8);
        cf_opts.set_compression_type(DBCompressionType::Zstd);

        let mut database_opts = speedb::Options::default();
        database_opts.set_compression_type(DBCompressionType::Zstd);
        database_opts.create_missing_column_families(true);
        database_opts.create_if_missing(true);
        // Atomic flush: a single flush() persists every column family together,
        // so a clean shutdown drains the memtables and the next `server start`
        // opens without replaying a multi-GB WAL (minutes of recovery).
        database_opts.set_atomic_flush(true);
        // Keep at most this many SST files open. speedb's default (-1) keeps
        // every file open, so open files grow with the store; beyond the cap
        // the least recently used files are closed and reopened when read.
        database_opts.set_max_open_files(Self::MAX_OPEN_FILES);

        let column_families: Vec<ColumnFamilyDescriptor> = Self::COLUMN_FAMILIES
            .iter()
            .map(|cf| ColumnFamilyDescriptor::new(*cf, cf_opts.clone()))
            .collect();
        let primary = Self {
            is_primary: true,
            db_path: path.into(),
            database: Database::new(speedb::DBWithThreadMode::open_cf_descriptors(
                &database_opts,
                path,
                column_families,
            )?),
            skipped_blocks: SkippedBlocks::default(),
            source_tip: SourceTip::default(),
        };

        // set db version
        primary.set_db_version_with_git_commit(
            IndexerStoreVersion::MAJOR,
            IndexerStoreVersion::MINOR,
            IndexerStoreVersion::PATCH,
        )?;

        // An existing database keeps the store version it was built with.
        // Refuse one this binary does not write, or it starts and serves old
        // data (the layout or the meaning of stored values changed between
        // versions).
        let version = primary.get_db_version()?;
        if !version.matches_binary() {
            bail!(
                "database {path:#?} has store version {}, but this binary needs {}.{}.{}. \
                 Delete the database directory and start again (the first boot restores \
                 a matching snapshot or builds from blocks).",
                version.major_minor_patch(),
                IndexerStoreVersion::MAJOR,
                IndexerStoreVersion::MINOR,
                IndexerStoreVersion::PATCH,
            );
        }
        persist_indexer_version(&version, path)?;

        if creation {
            let off_chain_usernames = OffChainUsernames::new()?;
            for (pk, username) in off_chain_usernames.usernames {
                use username::UsernameStore;
                primary.add_username(pk, &username)?;
            }
        }

        primary.load_skipped_blocks()?;
        Ok(primary)
    }

    /// Create a snapshot of the Indexer store
    pub fn create_snapshot(&self, output_file: &Path) -> Result<String> {
        use speedb::checkpoint::Checkpoint;

        let mut snapshot_temp_dir = output_file.to_path_buf();
        snapshot_temp_dir.set_extension("tmp-snapshot");

        // Read before the checkpoint: a running indexer may ingest in between,
        // so the manifest's best tip is at or below the snapshot's, never above
        // it. A restore that fetches from the manifest height then never leaves
        // a gap.
        let manifest = SnapshotManifest::of(self)?;

        Checkpoint::new(&self.database)?
            .create_checkpoint(&snapshot_temp_dir)
            .map_err(|e| anyhow!("Error creating database snapshot: {e}"))
            .and_then(|_| {
                // the store's own version, not this binary's: a newer binary
                // snapshotting an older store must not relabel it as current
                persist_indexer_version(&manifest.store_version, &snapshot_temp_dir)?;
                manifest.persist(&snapshot_temp_dir)?;
                archive_directory(&snapshot_temp_dir, output_file)
                    .with_context(|| "Failed to archive database")
            })
            .and_then(|_| {
                fs::remove_dir_all(&snapshot_temp_dir)
                    .with_context(|| format!("Failed to remove directory {snapshot_temp_dir:#?})"))
            })
            .map(|_| format!("Snapshot created and saved as {output_file:#?}"))
    }

    /// Create a read-only instance of an indexer store
    pub fn read_only(primary: &Path, secondary: &Path) -> Result<Self> {
        let mut cf_opts = speedb::Options::default();
        cf_opts.set_max_write_buffer_number(16);
        cf_opts.set_compression_type(DBCompressionType::Zstd);

        let mut database_opts = speedb::Options::default();
        database_opts.set_compression_type(DBCompressionType::Zstd);
        database_opts.create_missing_column_families(true);
        database_opts.create_if_missing(true);

        let column_families: Vec<ColumnFamilyDescriptor> = Self::COLUMN_FAMILIES
            .iter()
            .map(|cf| ColumnFamilyDescriptor::new(*cf, cf_opts.clone()))
            .collect();
        let read_only = Self {
            is_primary: false,
            db_path: secondary.into(),
            database: Database::new(speedb::DBWithThreadMode::open_cf_descriptors_as_secondary(
                &database_opts,
                primary,
                secondary,
                column_families,
            )?),
            skipped_blocks: SkippedBlocks::default(),
            source_tip: SourceTip::default(),
        };

        read_only.load_skipped_blocks()?;
        Ok(read_only)
    }
}

/// File a snapshot carries next to the database files, describing what it holds
pub const SNAPSHOT_MANIFEST: &str = "SNAPSHOT_MANIFEST";

/// What a snapshot holds: enough for a restore to reject one it cannot use, and
/// for a cold start to know the height to fetch blocks from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotManifest {
    pub store_version: IndexerStoreVersion,
    pub genesis_state_hash: Option<String>,
    pub best_block_height: Option<u32>,
    pub best_block_hash: Option<String>,
}

impl SnapshotManifest {
    fn of(store: &IndexerStore) -> Result<Self> {
        use crate::block::store::BlockStore;

        Ok(Self {
            store_version: store.get_db_version()?,
            genesis_state_hash: store.get_best_block_genesis_hash()?.map(|h| h.0),
            best_block_height: store.get_best_block_height()?,
            best_block_hash: store.get_best_block_hash()?.map(|h| h.0),
        })
    }

    fn persist(&self, dir: &Path) -> Result<()> {
        fs::write(dir.join(SNAPSHOT_MANIFEST), serde_json::to_vec(self)?)?;
        Ok(())
    }

    /// Read the manifest of a restored snapshot
    pub fn read(dir: &Path) -> Result<Self> {
        let path = dir.join(SNAPSHOT_MANIFEST);
        let bytes =
            fs::read(&path).with_context(|| format!("no snapshot manifest at {path:#?}"))?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    /// Why this binary cannot use the snapshot as-is, if it cannot
    fn incompatibility(&self, expected_genesis_hash: Option<&str>) -> Option<String> {
        if !self.store_version.matches_binary() {
            return Some(format!(
                "store version {} != this binary's {}.{}.{}",
                self.store_version.major_minor_patch(),
                IndexerStoreVersion::MAJOR,
                IndexerStoreVersion::MINOR,
                IndexerStoreVersion::PATCH,
            ));
        }

        match (expected_genesis_hash, self.genesis_state_hash.as_deref()) {
            (Some(expected), Some(actual)) if expected != actual => {
                Some(format!("genesis hash {actual} != expected {expected}"))
            }
            (Some(expected), None) => Some(format!(
                "snapshot has no best block, so its genesis hash cannot be checked against {expected}"
            )),
            _ => None,
        }
    }
}

/// Restore a snapshot of the Indexer store.
///
/// `snapshot_file` `-` reads the archive from stdin, so a download can be piped
/// straight in without holding the archive and the database on disk together.
///
/// The restored store must match this binary's store version and, when given,
/// `expected_genesis_hash` (a snapshot from another network or from before a
/// hardfork). Otherwise the restore dir is removed and this fails, leaving the
/// caller free to build the database from blocks instead.
pub fn restore_snapshot(
    snapshot_file: &Path,
    restore_dir: &Path,
    expected_genesis_hash: Option<&str>,
) -> Result<SnapshotManifest> {
    let from_stdin = snapshot_file == Path::new("-");

    if !from_stdin && !snapshot_file.exists() {
        bail!("Snapshot file {snapshot_file:#?} does not exist")
    } else if restore_dir.is_dir() {
        bail!("Restore dir {restore_dir:#?} must not exist")
    }

    let restored = if from_stdin {
        extract_archive(io::stdin().lock(), restore_dir)
    } else {
        File::open(snapshot_file).and_then(|file| extract_archive(file, restore_dir))
    }
    .with_context(|| format!("Failed to extract archive file {snapshot_file:#?}"))
    .and_then(|_| {
        let manifest = SnapshotManifest::read(restore_dir)?;
        match manifest.incompatibility(expected_genesis_hash) {
            Some(reason) => bail!("Snapshot {snapshot_file:#?} is not usable: {reason}"),
            None => Ok(manifest),
        }
    });

    match restored {
        Ok(manifest) => {
            info!(
                "Snapshot successfully restored (best block {:?} at height {:?}). Start mina indexer using `mina-indexer server start --database-dir {}`",
                manifest.best_block_hash,
                manifest.best_block_height,
                restore_dir.display()
            );
            Ok(manifest)
        }
        Err(e) => {
            // never leave a half-restored or unusable database behind
            let _ = fs::remove_dir_all(restore_dir);
            Err(e)
        }
    }
}

fn extract_archive(archive: impl io::Read, output_dir: &Path) -> io::Result<()> {
    debug!("Extracting to {}", output_dir.display());
    fs::create_dir_all(output_dir)?;

    tar::Archive::new(BufReader::new(archive)).unpack(output_dir)
}

fn archive_directory(input_dir: impl AsRef<Path>, output_file: impl AsRef<Path>) -> io::Result<()> {
    debug!(
        "Compressing {} to {}",
        input_dir.as_ref().display(),
        output_file.as_ref().display()
    );

    let mut archive = tar::Builder::new(BufWriter::new(File::create(output_file)?));
    read_dir(input_dir)?
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|ft| ft.is_file()))
        .for_each(|file| {
            archive
                .append_path_with_name(file.path(), file.file_name())
                .ok();
        });

    archive.finish()
}

impl<T> std::fmt::Debug for DbUpdate<T>
where
    T: std::fmt::Debug,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "apply:   {:#?}\nunapply: {:#?}",
            self.apply, self.unapply
        )
    }
}

/// For [UserCommandStore]
const COMMAND_KEY_PREFIX: &str = "user-";

/// Creates a new user command (transaction) database key for a public key
fn user_command_db_key_pk(pk: &str, n: u32) -> Vec<u8> {
    format!("{COMMAND_KEY_PREFIX}{pk}{n}").into_bytes()
}

pub fn persist_indexer_version(
    indexer_version: &IndexerStoreVersion,
    path: impl AsRef<Path>,
) -> Result<()> {
    let mut versioned = path.as_ref().to_path_buf();
    versioned.push("INDEXER_VERSION");
    if !versioned.exists() {
        debug!("persisting INDEXER_VERSION in the database directory");
        let serialized = serde_json::to_string(indexer_version)?;
        let mut file = std::fs::File::create(versioned)?;
        file.write_all(serialized.as_bytes())?;
    } else {
        debug!("INDEXER_VERSION file exists. Checking for compatability");
    }
    Ok(())
}

impl FixedKeys for IndexerStore {}

impl IndexerStore {
    pub fn db_stats(&self) -> String {
        self.database
            .property_value(speedb::properties::DBSTATS)
            .unwrap()
            .unwrap()
    }

    pub fn memtables_size(&self) -> String {
        self.database
            .property_value(speedb::properties::CUR_SIZE_ALL_MEM_TABLES)
            .unwrap()
            .unwrap()
    }

    /// Estimated live (logical) data size, over all column families
    pub fn estimate_live_data_size(&self) -> u64 {
        self.sum_cf_property(speedb::properties::ESTIMATE_LIVE_DATA_SIZE)
    }

    /// Estimated number of keys, over all column families
    pub fn estimate_num_keys(&self) -> u64 {
        self.sum_cf_property(speedb::properties::ESTIMATE_NUM_KEYS)
    }

    pub fn cur_size_all_mem_tables(&self) -> u64 {
        self.database
            .property_int_value(speedb::properties::CUR_SIZE_ALL_MEM_TABLES)
            .unwrap()
            .unwrap()
    }

    /// Total on-disk size of the store's SST files in bytes, over all column
    /// families — the actual disk footprint (unlike the logical
    /// [`estimate_live_data_size`]).
    ///
    /// [`estimate_live_data_size`]: Self::estimate_live_data_size
    pub fn total_sst_files_size(&self) -> u64 {
        self.sum_cf_property(speedb::properties::TOTAL_SST_FILES_SIZE)
    }

    /// Number of live SST files, over all column families and levels. speedb
    /// keeps up to [`MAX_OPEN_FILES`] of them open, so this is most of the
    /// process's open file descriptors.
    ///
    /// [`MAX_OPEN_FILES`]: Self::MAX_OPEN_FILES
    pub fn num_sst_files(&self) -> u64 {
        // the default `num_levels`
        const NUM_LEVELS: usize = 7;
        (0..NUM_LEVELS)
            .map(|level| self.sum_cf_property(&speedb::properties::num_files_at_level(level)))
            .sum()
    }

    /// Most SST files the primary store keeps open at once: below the
    /// documented minimum `ulimit -n` of 4096, with room for sockets and block
    /// files
    pub const MAX_OPEN_FILES: i32 = 3072;

    /// A column family is fragmented when it holds more SST files than this...
    const FRAGMENTED_MIN_FILES: u64 = 16;
    /// ...and they average less than this many bytes.
    const FRAGMENTED_MAX_AVG_FILE_BYTES: u64 = 1024 * 1024;

    /// Merges the SST files of every column family that holds many tiny ones,
    /// and returns how many column families it compacted.
    ///
    /// Every flush writes a file for each column family with new data, and
    /// every checkpoint flushes (the images write one an hour). In a column
    /// family whose keys only grow, such as one sorted by block height, a new
    /// file never overlaps the files below it, so speedb moves it down a level
    /// whole instead of merging it. That level stays far below its size limit,
    /// so it is never compacted, and the files pile up, each one held open up
    /// to [`MAX_OPEN_FILES`]. A manual compaction that rewrites the bottom
    /// level merges them.
    ///
    /// [`MAX_OPEN_FILES`]: Self::MAX_OPEN_FILES
    pub fn compact_fragmented_column_families(&self) -> usize {
        let mut opts = speedb::CompactOptions::default();
        opts.set_bottommost_level_compaction(speedb::BottommostLevelCompaction::Force);
        let mut compacted = 0;
        for cf in Self::cf_names() {
            let files = self.cf_num_sst_files(cf);
            let bytes = self.cf_property(cf, speedb::properties::TOTAL_SST_FILES_SIZE);
            if files <= Self::FRAGMENTED_MIN_FILES
                || bytes / files >= Self::FRAGMENTED_MAX_AVG_FILE_BYTES
            {
                continue;
            }
            if let Some(handle) = self.database.cf_handle(cf) {
                self.database
                    .compact_range_cf_opt(handle, None::<&[u8]>, None::<&[u8]>, &opts);
                debug!(
                    "Compacted column family {cf}: {files} SST files of {bytes} bytes -> {}",
                    self.cf_num_sst_files(cf)
                );
                compacted += 1;
            }
        }
        compacted
    }

    /// Number of SST files of one column family, over all levels
    fn cf_num_sst_files(&self, cf: &str) -> u64 {
        // the default `num_levels`
        const NUM_LEVELS: usize = 7;
        (0..NUM_LEVELS)
            .map(|level| self.cf_property(cf, &speedb::properties::num_files_at_level(level)))
            .sum()
    }

    /// Names of all column families of the store, `default` included
    fn cf_names() -> impl Iterator<Item = &'static str> {
        std::iter::once(speedb::DEFAULT_COLUMN_FAMILY_NAME)
            .chain(Self::COLUMN_FAMILIES.iter().copied())
    }

    /// Integer property of one column family, `0` if it is unavailable
    fn cf_property(&self, cf: &str, prop: &speedb::properties::PropName) -> u64 {
        self.database
            .cf_handle(cf)
            .and_then(|cf| self.database.property_int_value_cf(cf, prop).ok().flatten())
            .unwrap_or(0)
    }

    /// Integer property, summed over all column families.
    ///
    /// The database-level `property_int_value` reads only the `default` column
    /// family, which holds almost no data: the store keeps its data in the
    /// named column families.
    fn sum_cf_property(&self, prop: &speedb::properties::PropName) -> u64 {
        Self::cf_names().map(|cf| self.cf_property(cf, prop)).sum()
    }

    /// Integer database-wide property, `0` if it is unavailable
    fn db_property(&self, prop: &speedb::properties::PropName) -> u64 {
        self.database
            .property_int_value(prop)
            .ok()
            .flatten()
            .unwrap_or(0)
    }

    /// Bytes of RAM the speedb block caches are currently using (read working
    /// set).
    ///
    /// The `default` column family has its own cache. The named column
    /// families share one cache: their options are clones of one `Options`,
    /// so they share its table factory. Any one of them reports the full
    /// shared cache; a sum would count it once per column family.
    pub fn block_cache_usage(&self) -> u64 {
        let prop = speedb::properties::BLOCK_CACHE_USAGE;
        self.cf_property(speedb::DEFAULT_COLUMN_FAMILY_NAME, prop)
            + self.cf_property(Self::COLUMN_FAMILIES[0], prop)
    }

    /// Estimated bytes of RAM held by SST index/filter blocks ("table
    /// readers"), over all column families.
    pub fn table_readers_mem(&self) -> u64 {
        self.sum_cf_property(speedb::properties::ESTIMATE_TABLE_READERS_MEM)
    }

    /// Number of compactions currently running (database-wide).
    pub fn num_running_compactions(&self) -> u64 {
        self.db_property(speedb::properties::NUM_RUNNING_COMPACTIONS)
    }

    /// `1` if a compaction is pending in at least one column family, else `0`
    /// (compaction backlog).
    pub fn compaction_pending(&self) -> u64 {
        let prop = speedb::properties::COMPACTION_PENDING;
        Self::cf_names()
            .any(|cf| self.cf_property(cf, prop) > 0)
            .into()
    }
}

#[cfg(test)]
mod property_tests {
    use super::IndexerStore;
    use tempfile::TempDir;

    /// Writes `n` keys of 1 KiB to the column family `cf`
    fn fill(store: &IndexerStore, cf: &str, n: u32) -> anyhow::Result<()> {
        let cf = store.database.cf_handle(cf).expect("column family");
        for i in 0..n {
            store.database.put_cf(cf, i.to_be_bytes(), [7u8; 1024])?;
        }
        // `flush()` alone writes only the `default` column family
        store.database.flush_cf(cf)?;
        Ok(())
    }

    #[test]
    fn size_properties_cover_every_column_family() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let store = IndexerStore::new(dir.path(), true)?;
        let (a, b) = (
            IndexerStore::COLUMN_FAMILIES[0],
            IndexerStore::COLUMN_FAMILIES[1],
        );

        fill(&store, a, 1000)?;
        fill(&store, b, 1000)?;

        // the database-level read sees the `default` column family only
        let default_only = store
            .database
            .property_int_value(speedb::properties::TOTAL_SST_FILES_SIZE)?
            .unwrap_or(0);
        let prop = speedb::properties::TOTAL_SST_FILES_SIZE;
        let (size_a, size_b) = (store.cf_property(a, prop), store.cf_property(b, prop));
        assert!(size_a > 0 && size_b > 0);
        assert_eq!(store.total_sst_files_size(), default_only + size_a + size_b);
        assert!(store.num_sst_files() >= 2);
        assert!(store.estimate_num_keys() >= 2000);
        assert!(store.estimate_live_data_size() > 0);
        Ok(())
    }

    /// Writes `rounds` batches of growing keys to the column family `cf`, with
    /// a checkpoint after each batch, as the periodic checkpoints do: a
    /// checkpoint flushes every column family.
    fn append_with_checkpoints(store: &IndexerStore, cf: &str, rounds: u32) -> anyhow::Result<()> {
        let checkpoints = TempDir::new()?;
        let handle = store.database.cf_handle(cf).expect("column family");
        for round in 0..rounds {
            for i in 0..50u32 {
                store
                    .database
                    .put_cf(handle, (round * 50 + i).to_be_bytes(), [7u8; 64])?;
            }
            let dir = checkpoints.path().join(round.to_string());
            speedb::checkpoint::Checkpoint::new(&store.database)?.create_checkpoint(&dir)?;
            std::fs::remove_dir_all(&dir)?;
        }
        Ok(())
    }

    #[test]
    fn growing_keys_leave_one_file_per_checkpoint() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let store = IndexerStore::new(dir.path(), true)?;
        let cf = IndexerStore::COLUMN_FAMILIES[0];

        append_with_checkpoints(&store, cf, 40)?;

        // each file is moved down a level whole, never merged
        let files = store.cf_num_sst_files(cf);
        assert!(files >= 30, "{files} files");
        Ok(())
    }

    #[test]
    fn compaction_merges_the_files_of_fragmented_column_families() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let store = IndexerStore::new(dir.path(), true)?;
        let cf = IndexerStore::COLUMN_FAMILIES[0];
        append_with_checkpoints(&store, cf, 40)?;

        assert_eq!(store.compact_fragmented_column_families(), 1);

        let files = store.cf_num_sst_files(cf);
        assert!(files <= 2, "{files} files");
        // every key is still there
        let handle = store.database.cf_handle(cf).expect("column family");
        for key in 0..40 * 50u32 {
            assert!(store.database.get_cf(handle, key.to_be_bytes())?.is_some());
        }
        Ok(())
    }

    #[test]
    fn compaction_leaves_column_families_with_few_files_alone() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let store = IndexerStore::new(dir.path(), true)?;
        let cf = IndexerStore::COLUMN_FAMILIES[0];
        append_with_checkpoints(&store, cf, 10)?;
        let files = store.cf_num_sst_files(cf);

        assert_eq!(store.compact_fragmented_column_families(), 0);
        assert_eq!(store.cf_num_sst_files(cf), files);
        Ok(())
    }

    #[test]
    fn store_caps_its_open_files() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let _store = IndexerStore::new(dir.path(), true)?;

        // speedb writes the options it opened with to an `OPTIONS-*` file
        let options = std::fs::read_dir(dir.path())?
            .filter_map(|entry| entry.ok())
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("OPTIONS-"))
            .map(|entry| std::fs::read_to_string(entry.path()))
            .collect::<Result<Vec<_>, _>>()?;
        let expected = format!("max_open_files={}", IndexerStore::MAX_OPEN_FILES);
        assert!(!options.is_empty());
        assert!(options.iter().all(|text| text.contains(&expected)));
        Ok(())
    }

    #[test]
    fn named_column_families_share_one_block_cache() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let store = IndexerStore::new(dir.path(), true)?;
        let (a, b) = (
            IndexerStore::COLUMN_FAMILIES[0],
            IndexerStore::COLUMN_FAMILIES[1],
        );

        fill(&store, a, 1000)?;

        // read only from `a`: its blocks go into the cache
        let cf = store.database.cf_handle(a).expect("column family");
        for i in 0..1000u32 {
            assert!(store.database.get_cf(cf, i.to_be_bytes())?.is_some());
        }

        let prop = speedb::properties::BLOCK_CACHE_USAGE;
        let usage_a = store.cf_property(a, prop);
        assert!(usage_a > 0);
        // `b` was never read, so it reports `a`'s blocks only if the cache is
        // shared
        assert_eq!(store.cf_property(b, prop), usage_a);
        // the `default` column family has its own cache
        let usage_default = store.cf_property(speedb::DEFAULT_COLUMN_FAMILY_NAME, prop);
        assert!(usage_default < usage_a);
        assert_eq!(store.block_cache_usage(), usage_default + usage_a);
        Ok(())
    }
}
