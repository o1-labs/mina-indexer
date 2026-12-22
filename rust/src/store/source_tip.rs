//! The newest block the block source holds, as the block fetcher last listed
//! it. `/readyz` reads it: an indexer that holds the source's newest block is
//! caught up, however old that block is, since the chain itself may be slow.
//!
//! It is kept in memory only. It is unknown until the fetcher completes a
//! listing, and without a fetcher (`--block-source` not set).

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

/// The source's newest block height, and when the fetcher listed it
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListedTip {
    pub height: u32,
    pub listed_at: Instant,
}

#[derive(Debug, Default)]
pub struct SourceTip(Mutex<Option<ListedTip>>);

impl SourceTip {
    /// Records `height` as the source's newest block, listed now
    pub fn set(&self, height: u32) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(ListedTip {
            height,
            listed_at: Instant::now(),
        });
    }

    pub fn get(&self) -> Option<ListedTip> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ListedTip {
    /// Whether an indexer whose best tip is at `tip_height` holds the source's
    /// newest block, by a listing at most `max_age` old
    pub fn caught_up(&self, tip_height: u32, max_age: Duration) -> bool {
        self.listed_at.elapsed() <= max_age && tip_height >= self.height
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caught_up_needs_the_newest_block_and_a_recent_listing() {
        let tip = SourceTip::default();
        assert_eq!(tip.get(), None);

        tip.set(100);
        let listed = tip.get().unwrap();
        assert_eq!(listed.height, 100);

        let minute = Duration::from_secs(60);
        assert!(listed.caught_up(100, minute));
        assert!(listed.caught_up(101, minute));
        assert!(!listed.caught_up(99, minute), "behind the source");

        let old = ListedTip {
            listed_at: Instant::now() - 2 * minute,
            ..listed
        };
        assert!(!old.caught_up(100, minute), "the listing is too old to tell");
    }
}
