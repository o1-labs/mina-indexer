//! Blocks the indexer skipped: blocks it failed to apply, and holes the
//! startup chain check found in the canonical chain.
//!
//! Ingestion does not stop at a block it cannot apply: the block is logged,
//! counted and skipped, and every other block is still ingested. A skipped
//! block is a correctness problem all the same. If it is canonical, the chain
//! stalls at its height. If it was partly applied, the data derived from it
//! may be wrong. This registry keeps the skipped blocks so that `/readyz` can
//! report them.
//!
//! The registry is kept in the database, under one key of the default column
//! family, and loaded when the store opens. A restart does not clear it: a
//! block leaves it only when a later attempt applies it, or, for a hole the
//! chain check found, when a later check no longer finds it. Nothing bounds
//! it: `/readyz` lists the lowest [`MAX_LISTED_SKIPPED_BLOCKS`] and counts
//! them all.

use super::IndexerStore;
use crate::{
    base::state_hash::StateHash, block::store::BlockStore, canonicity::store::CanonicityStore,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard},
};

/// The key of the registry in the default column family
const SKIPPED_BLOCKS_KEY: &[u8] = b"skipped_blocks";

/// `/readyz` lists at most this many skipped blocks, the lowest first
pub const MAX_LISTED_SKIPPED_BLOCKS: usize = 100;

/// The longest error message kept for a block, in characters
const MAX_DETAIL_LEN: usize = 500;

/// Why a block is in the registry
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    /// The indexer tried to apply the block and failed
    ApplyFailed,

    /// The startup chain check found the block missing from, or not linked
    /// into, the canonical chain
    ChainCheck,
}

/// A block the indexer skipped
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedBlock {
    pub height: u32,
    pub state_hash: String,
    pub reason: SkipReason,

    /// How many times the indexer tried to apply the block and failed (0 for
    /// a block the chain check found)
    pub attempts: u32,

    /// The last error, or what the chain check found
    pub detail: String,
}

/// The state of this process's chain check
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChainCheck {
    /// This process does not check the chain
    #[default]
    NotRun,
    Running,
    Done,

    /// The check stopped with an error: the chain is not known to be whole
    Failed,
}

type Blocks = BTreeMap<(u32, String), SkippedBlock>;

#[derive(Debug, Default)]
struct Inner {
    /// Ordered by height, then state hash
    blocks: Blocks,
    chain_check: ChainCheck,
}

/// The registry of skipped blocks, held in memory and written through to the
/// database
#[derive(Debug, Default)]
pub struct SkippedBlocks(Mutex<Inner>);

impl SkippedBlocks {
    /// The skipped blocks, lowest height first, at most `max`
    pub fn list(&self, max: usize) -> Vec<SkippedBlock> {
        self.lock().blocks.values().take(max).cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.lock().blocks.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().blocks.is_empty()
    }

    pub fn chain_check(&self) -> ChainCheck {
        self.lock().chain_check
    }

    pub fn set_chain_check(&self, chain_check: ChainCheck) {
        self.lock().chain_check = chain_check;
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // the registry holds plain data, so it is still usable after a panic
        // in another thread that held the lock
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl IndexerStore {
    /// Load the registry of skipped blocks from the database
    pub fn load_skipped_blocks(&self) -> anyhow::Result<()> {
        let blocks: Vec<SkippedBlock> = match self.database.get(SKIPPED_BLOCKS_KEY)? {
            Some(bytes) => serde_json::from_slice(&bytes)?,
            None => vec![],
        };

        self.skipped_blocks.lock().blocks = blocks
            .into_iter()
            .map(|block| ((block.height, block.state_hash.clone()), block))
            .collect();
        Ok(())
    }

    /// Record a failed attempt to apply the block
    pub fn record_skipped_block(
        &self,
        height: u32,
        state_hash: &StateHash,
        error: &str,
    ) -> anyhow::Result<()> {
        self.update_skipped_blocks(|blocks| {
            let block = blocks
                .entry((height, state_hash.to_string()))
                .or_insert_with(|| SkippedBlock {
                    height,
                    state_hash: state_hash.to_string(),
                    reason: SkipReason::ApplyFailed,
                    attempts: 0,
                    detail: String::new(),
                });

            // a block the chain check found that then fails to apply is
            // reported by its error
            block.reason = SkipReason::ApplyFailed;
            block.attempts = block.attempts.saturating_add(1);
            block.detail = truncate(error);
            true
        })
    }

    /// Remove the block: an attempt applied it
    pub fn resolve_skipped_block(&self, height: u32, state_hash: &StateHash) -> anyhow::Result<()> {
        self.update_skipped_blocks(|blocks| {
            // the common case, nothing skipped, allocates nothing
            !blocks.is_empty()
                && blocks
                    .remove(&(height, state_hash.to_string()))
                    .is_some()
        })
    }

    /// Walk the canonical chain (see [`canonical_chain_problems`]) and
    /// replace the blocks an earlier check found with the blocks this one
    /// finds. Blocks that failed to apply stay.
    pub fn check_canonical_chain(&self) -> anyhow::Result<()> {
        let found = canonical_chain_problems(self)?;

        self.update_skipped_blocks(|blocks| {
            let before = blocks.clone();
            blocks.retain(|_, block| block.reason == SkipReason::ApplyFailed);

            for block in found {
                blocks
                    .entry((block.height, block.state_hash.clone()))
                    .or_insert(block);
            }
            *blocks != before
        })
    }

    /// Change the registry and, if `update` says it changed it, write it to
    /// the database. The lock is held until the write is done, so the
    /// database always holds the last change.
    fn update_skipped_blocks(&self, update: impl FnOnce(&mut Blocks) -> bool) -> anyhow::Result<()> {
        let mut inner = self.skipped_blocks.lock();
        if !update(&mut inner.blocks) {
            return Ok(());
        }

        if inner.blocks.is_empty() {
            self.database.delete(SKIPPED_BLOCKS_KEY)?;
        } else {
            let blocks: Vec<_> = inner.blocks.values().collect();
            self.database
                .put(SKIPPED_BLOCKS_KEY, serde_json::to_vec(&blocks)?)?;
        }
        Ok(())
    }
}

/// Walk the canonical chain from its lowest height to the best tip and return
/// what is missing from it. Each canonical block names its parent, so a hole
/// is reported by the hash of the block it lacks:
///
/// - a canonical block that the store does not hold
/// - a run of heights with no canonical block, below a height that has one:
///   the parent of the canonical block above the run is missing
/// - a canonical block whose parent is not the canonical block below it
///
/// The canonical chain may end below the best tip: heights above its highest
/// canonical block are not a hole. Every read is a point lookup.
pub fn canonical_chain_problems(store: &IndexerStore) -> anyhow::Result<Vec<SkippedBlock>> {
    let (Some(root), Some(best)) = (
        store.get_canonical_root_height()?,
        store.get_best_block_height()?,
    ) else {
        return Ok(vec![]);
    };

    let mut problems = vec![];
    let mut problem = |height: u32, state_hash: &StateHash, detail: String| {
        problems.push(SkippedBlock {
            height,
            state_hash: state_hash.to_string(),
            reason: SkipReason::ChainCheck,
            attempts: 0,
            detail,
        })
    };

    // the canonical block one height down, if there is one
    let mut below: Option<StateHash> = None;
    // the lowest height of the run of heights with no canonical block, if
    // the walk is in one
    let mut hole_from: Option<u32> = None;

    for height in root..=best {
        let Some(state_hash) = store.get_canonical_hash_at_height(height)? else {
            hole_from.get_or_insert(height);
            below = None;
            continue;
        };

        if store.get_block_height(&state_hash)?.is_none() {
            problem(
                height,
                &state_hash,
                "the canonical block at this height is not in the store".to_string(),
            );
        }

        match (store.get_block_parent_hash(&state_hash)?, hole_from.take()) {
            // the root's parent is not in the store
            (None, _) if height == root => {}
            (None, _) => problem(
                height,
                &state_hash,
                "the canonical block at this height has no parent hash".to_string(),
            ),
            (Some(parent), Some(from)) => problem(
                height - 1,
                &parent,
                format!(
                    "no canonical block at heights {from} to {}: this block, the parent of the \
                     canonical block {state_hash} at height {height}, is missing",
                    height - 1
                ),
            ),
            (Some(parent), None) => {
                if let Some(below) = below.as_ref().filter(|below| **below != parent) {
                    problem(
                        height,
                        &state_hash,
                        format!(
                            "its parent {parent} is not the canonical block {below} at height {}",
                            height - 1
                        ),
                    );
                }
            }
        }

        below = Some(state_hash);
    }

    Ok(problems)
}

fn truncate(error: &str) -> String {
    match error.char_indices().nth(MAX_DETAIL_LEN) {
        Some((end, _)) => format!("{}…", &error[..end]),
        None => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::{SkipReason, SkippedBlock, MAX_DETAIL_LEN};
    use crate::{
        base::state_hash::StateHash,
        block::store::BlockStore,
        canonicity::store::CanonicityStore,
        store::{column_families::ColumnFamilyHelpers, fixed_keys::FixedKeys, IndexerStore},
    };
    use speedb::WriteBatch;

    fn hash(n: u32) -> StateHash {
        format!("3N{n:0>50}").into()
    }

    /// `(height, reason, attempts)` of each skipped block
    fn registry(store: &IndexerStore) -> Vec<(u32, SkipReason, u32)> {
        store
            .skipped_blocks
            .list(usize::MAX)
            .into_iter()
            .map(|b| (b.height, b.reason, b.attempts))
            .collect()
    }

    #[test]
    fn records_attempts_and_lists_by_height() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = IndexerStore::new(dir.path(), true)?;
        assert!(store.skipped_blocks.is_empty());

        store.record_skipped_block(20, &hash(2), "first")?;
        store.record_skipped_block(10, &hash(1), "boom")?;
        store.record_skipped_block(20, &hash(2), "second")?;

        assert_eq!(
            store.skipped_blocks.list(usize::MAX),
            vec![
                SkippedBlock {
                    height: 10,
                    state_hash: hash(1).to_string(),
                    reason: SkipReason::ApplyFailed,
                    attempts: 1,
                    detail: "boom".to_string(),
                },
                SkippedBlock {
                    height: 20,
                    state_hash: hash(2).to_string(),
                    reason: SkipReason::ApplyFailed,
                    attempts: 2,
                    detail: "second".to_string(),
                },
            ]
        );

        // the list is cut, the registry is not
        assert_eq!(store.skipped_blocks.list(1).len(), 1);
        assert_eq!(store.skipped_blocks.len(), 2);
        Ok(())
    }

    #[test]
    fn a_block_that_is_applied_later_is_removed() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = IndexerStore::new(dir.path(), true)?;
        store.record_skipped_block(10, &hash(1), "boom")?;
        store.record_skipped_block(11, &hash(2), "boom")?;

        store.resolve_skipped_block(10, &hash(1))?;
        // resolving a block that was never skipped changes nothing
        store.resolve_skipped_block(12, &hash(3))?;
        assert_eq!(registry(&store), vec![(11, SkipReason::ApplyFailed, 1)]);

        store.resolve_skipped_block(11, &hash(2))?;
        assert!(store.skipped_blocks.is_empty());
        Ok(())
    }

    #[test]
    fn the_registry_survives_a_restart_and_is_not_bounded() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        {
            let store = IndexerStore::new(dir.path(), true)?;
            for n in 0..150 {
                store.record_skipped_block(n, &hash(n), "boom")?;
            }
            store.resolve_skipped_block(0, &hash(0))?;
        }

        let store = IndexerStore::new(dir.path(), false)?;
        assert_eq!(store.skipped_blocks.len(), 149);
        assert_eq!(store.skipped_blocks.list(1)[0].height, 1);

        // the last block removed also removes the key
        for n in 1..150 {
            store.resolve_skipped_block(n, &hash(n))?;
        }
        drop(store);
        let store = IndexerStore::new(dir.path(), false)?;
        assert!(store.skipped_blocks.is_empty());
        Ok(())
    }

    #[test]
    fn a_long_error_is_cut() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = IndexerStore::new(dir.path(), true)?;
        store.record_skipped_block(1, &hash(1), &"é".repeat(2 * MAX_DETAIL_LEN))?;

        let detail = &store.skipped_blocks.list(1)[0].detail;
        assert_eq!(detail.chars().count(), MAX_DETAIL_LEN + 1);
        assert!(detail.ends_with('…'));
        Ok(())
    }

    const ROOT: u32 = 1000;

    /// A store holding blocks `hash(0)` to `hash(len)` at heights `ROOT` to
    /// `ROOT + len`, each the child of the one below, with `hash(len)` the
    /// best tip. Every block is canonical except those at the `holes`.
    fn chain(dir: &std::path::Path, len: u32, holes: &[u32]) -> anyhow::Result<IndexerStore> {
        let store = IndexerStore::new(dir, true)?;

        let mut batch = WriteBatch::default();
        for n in 0..=len {
            store.set_block_height_batch(&hash(n), ROOT + n, &mut batch)?;
            if n > 0 {
                store.set_block_parent_hash_batch(&hash(n), &hash(n - 1), &mut batch)?;
            }
        }
        store.database.write(batch)?;

        for n in (0..=len).filter(|n| !holes.contains(n)) {
            store.add_canonical_block(ROOT + n, 0, &hash(n), &hash(0), None)?;
        }
        store
            .database
            .put(IndexerStore::BEST_TIP_STATE_HASH_KEY, hash(len).0.as_bytes())?;
        Ok(store)
    }

    #[test]
    fn a_whole_chain_has_no_problems() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = chain(dir.path(), 5, &[])?;

        store.check_canonical_chain()?;
        assert!(store.skipped_blocks.is_empty());
        Ok(())
    }

    #[test]
    fn a_chain_that_ends_below_the_tip_has_no_problems() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = chain(dir.path(), 5, &[4, 5])?;

        store.check_canonical_chain()?;
        assert!(store.skipped_blocks.is_empty());
        Ok(())
    }

    #[test]
    fn a_hole_is_reported_by_the_hash_its_child_names() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = chain(dir.path(), 6, &[2, 3])?;

        store.check_canonical_chain()?;
        let found = store.skipped_blocks.list(usize::MAX);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            (found[0].height, found[0].state_hash.as_str()),
            (ROOT + 3, hash(3).0.as_str())
        );
        assert_eq!(found[0].reason, SkipReason::ChainCheck);
        assert!(
            found[0]
                .detail
                .starts_with(&format!("no canonical block at heights {} to {}", ROOT + 2, ROOT + 3)),
            "{}",
            found[0].detail
        );
        Ok(())
    }

    #[test]
    fn a_broken_link_and_a_missing_block_are_reported() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = chain(dir.path(), 4, &[])?;

        // the block at ROOT + 2 names another parent
        let mut batch = WriteBatch::default();
        store.set_block_parent_hash_batch(&hash(2), &hash(99), &mut batch)?;
        store.database.write(batch)?;

        // the store does not hold the block at ROOT + 3
        store
            .database
            .delete_cf(store.block_height_cf(), hash(3).0.as_bytes())?;

        store.check_canonical_chain()?;
        assert_eq!(
            registry(&store),
            vec![
                (ROOT + 2, SkipReason::ChainCheck, 0),
                (ROOT + 3, SkipReason::ChainCheck, 0)
            ]
        );
        Ok(())
    }

    #[test]
    fn a_check_replaces_what_an_earlier_check_found() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = chain(dir.path(), 4, &[2])?;
        store.record_skipped_block(ROOT + 9, &hash(9), "boom")?;

        store.check_canonical_chain()?;
        assert_eq!(
            registry(&store),
            vec![
                (ROOT + 2, SkipReason::ChainCheck, 0),
                (ROOT + 9, SkipReason::ApplyFailed, 1)
            ]
        );

        // the hole is filled: the next check drops it, the failed block stays
        store.add_canonical_block(ROOT + 2, 0, &hash(2), &hash(0), None)?;
        store.check_canonical_chain()?;
        assert_eq!(registry(&store), vec![(ROOT + 9, SkipReason::ApplyFailed, 1)]);
        Ok(())
    }
}
