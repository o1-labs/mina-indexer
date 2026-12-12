//! Blocks the indexer failed to apply and skipped.
//!
//! Ingestion does not stop at a block it cannot apply: the block is logged,
//! counted and skipped, and every other block is still ingested. A skipped
//! block is a correctness problem all the same. If it is canonical, the chain
//! stalls at its height. If it was partly applied, the data derived from it
//! may be wrong. This registry keeps the skipped blocks so that `/readyz` can
//! report them.
//!
//! The registry is in memory only: it starts empty with the process. A block
//! that fails on each attempt is recorded again on the first attempt after a
//! restart.

use crate::base::state_hash::StateHash;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    sync::{Mutex, MutexGuard},
};

/// The registry holds at most this many blocks. Blocks skipped beyond it are
/// counted but not listed, so a long run of failures cannot grow it.
pub const MAX_LISTED_SKIPPED_BLOCKS: usize = 100;

/// A block the indexer failed to apply
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SkippedBlock {
    pub height: u32,
    pub state_hash: String,

    /// How many times the indexer tried to apply the block and failed
    pub attempts: u32,
}

#[derive(Debug, Default)]
struct Inner {
    /// Ordered by height, then state hash
    listed: BTreeMap<(u32, String), SkippedBlock>,

    /// Failures of blocks that did not fit in `listed`
    unlisted: u64,
}

/// The blocks the indexer failed to apply since the process started
#[derive(Debug, Default)]
pub struct SkippedBlocks(Mutex<Inner>);

impl SkippedBlocks {
    /// Record a failed attempt to apply the block
    pub fn record(&self, height: u32, state_hash: &StateHash) {
        let mut inner = self.lock();
        let key = (height, state_hash.to_string());

        if let Some(block) = inner.listed.get_mut(&key) {
            block.attempts = block.attempts.saturating_add(1);
        } else if inner.listed.len() < MAX_LISTED_SKIPPED_BLOCKS {
            let block = SkippedBlock {
                height,
                state_hash: key.1.clone(),
                attempts: 1,
            };
            inner.listed.insert(key, block);
        } else {
            inner.unlisted = inner.unlisted.saturating_add(1);
        }
    }

    /// Forget the block: a later attempt applied it
    pub fn resolve(&self, height: u32, state_hash: &StateHash) {
        let mut inner = self.lock();

        // the common case: nothing was skipped
        if !inner.listed.is_empty() {
            inner.listed.remove(&(height, state_hash.to_string()));
        }
    }

    /// The skipped blocks, lowest height first
    pub fn list(&self) -> Vec<SkippedBlock> {
        self.lock().listed.values().cloned().collect()
    }

    /// Failures of blocks beyond [`MAX_LISTED_SKIPPED_BLOCKS`]
    pub fn unlisted(&self) -> u64 {
        self.lock().unlisted
    }

    pub fn is_empty(&self) -> bool {
        let inner = self.lock();
        inner.listed.is_empty() && inner.unlisted == 0
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // the registry holds plain data, so it is still usable after a panic
        // in another thread that held the lock
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::{SkippedBlock, SkippedBlocks, MAX_LISTED_SKIPPED_BLOCKS};
    use crate::base::state_hash::StateHash;

    fn hash(n: usize) -> StateHash {
        format!("3N{n:0>50}").into()
    }

    #[test]
    fn records_attempts_and_lists_by_height() {
        let skipped = SkippedBlocks::default();
        assert!(skipped.is_empty());

        skipped.record(20, &hash(2));
        skipped.record(10, &hash(1));
        skipped.record(20, &hash(2));

        assert_eq!(
            skipped.list(),
            vec![
                SkippedBlock {
                    height: 10,
                    state_hash: hash(1).to_string(),
                    attempts: 1,
                },
                SkippedBlock {
                    height: 20,
                    state_hash: hash(2).to_string(),
                    attempts: 2,
                },
            ]
        );
        assert!(!skipped.is_empty());
    }

    #[test]
    fn a_block_that_is_applied_later_is_forgotten() {
        let skipped = SkippedBlocks::default();
        skipped.record(10, &hash(1));
        skipped.record(11, &hash(2));

        skipped.resolve(10, &hash(1));
        // resolving a block that was never skipped changes nothing
        skipped.resolve(12, &hash(3));

        assert_eq!(skipped.list().len(), 1);
        assert_eq!(skipped.list()[0].height, 11);

        skipped.resolve(11, &hash(2));
        assert!(skipped.is_empty());
    }

    #[test]
    fn the_list_is_bounded() {
        let skipped = SkippedBlocks::default();
        for n in 0..MAX_LISTED_SKIPPED_BLOCKS + 5 {
            skipped.record(n as u32, &hash(n));
        }

        assert_eq!(skipped.list().len(), MAX_LISTED_SKIPPED_BLOCKS);
        assert_eq!(skipped.unlisted(), 5);

        // a listed block still counts its attempts when the list is full
        skipped.record(0, &hash(0));
        assert_eq!(skipped.list()[0].attempts, 2);
        assert_eq!(skipped.unlisted(), 5);
    }
}
