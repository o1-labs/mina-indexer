//! The blocks a `transactions` global slot / date range covers
//!
//! A range is given by global slot and date bounds. It covers the blocks
//! whose global slot is in the slot bounds and whose date is in the date
//! bounds. A block's date is the start of its slot.
//!
//! Slot durations and genesis times change at hard forks, so a date is not
//! turned into a slot by arithmetic: it is looked up in the global slot
//! index, where block dates grow with their slots.

use crate::{
    base::state_hash::StateHash,
    block::store::BlockStore,
    store::IndexerStore,
    utility::store::common::{block_u32_prefix_from_key, state_hash_suffix, U32_LEN},
};
use speedb::{Direction, IteratorMode};

/// The blocks by global slot, as a range reads them
pub trait BlocksBySlot {
    /// The first block at or after global slot `slot`: its slot and date
    /// (millis)
    fn first_block_from(&self, slot: u32) -> anyhow::Result<Option<(u32, i64)>>;

    /// The slot of the last block before global slot `end` (exclusive), or of
    /// the last block when there is no `end`
    fn last_block_slot_before(&self, end: Option<u32>) -> anyhow::Result<Option<u32>>;

    /// The heights of the blocks at global slot `slot`
    fn heights_at(&self, slot: u32) -> anyhow::Result<Vec<u32>>;
}

/// Query bounds, each optional
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Bounds<T> {
    pub gt: Option<T>,
    pub gte: Option<T>,
    pub lt: Option<T>,
    pub lte: Option<T>,
}

/// The blocks in a global slot / date range
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotRange {
    /// The first global slot with a block in the range
    pub first_slot: u32,

    /// The last global slot with a block in the range
    pub last_slot: u32,

    /// The least height of the blocks at the first slot
    pub min_height: u32,

    /// The greatest height of the blocks at the last slot
    pub max_height: u32,
}

impl SlotRange {
    /// The blocks in global slot bounds `slots` and date bounds `dates`
    /// (millis), or `None` when no block is in them
    pub fn find(
        blocks: &impl BlocksBySlot,
        slots: Bounds<u32>,
        dates: Bounds<i64>,
    ) -> anyhow::Result<Option<Self>> {
        // inclusive start, exclusive end
        let mut start = [slots.gte, slots.gt.map(|gt| gt.saturating_add(1))]
            .into_iter()
            .flatten()
            .max()
            .unwrap_or_default();
        let mut end = [slots.lte.map(|lte| lte.saturating_add(1)), slots.lt]
            .into_iter()
            .flatten()
            .min();

        // a date bound is the first slot with a block at or after the date
        for millis in [dates.gte, dates.gt.map(|gt| gt.saturating_add(1))]
            .into_iter()
            .flatten()
        {
            match first_slot_at_or_after(blocks, millis)? {
                Some(slot) => start = start.max(slot),
                // every block is earlier
                None => return Ok(None),
            }
        }
        for millis in [dates.lt, dates.lte.map(|lte| lte.saturating_add(1))]
            .into_iter()
            .flatten()
        {
            // none: every block is earlier, so the date ends nothing
            if let Some(slot) = first_slot_at_or_after(blocks, millis)? {
                end = Some(end.map_or(slot, |end| end.min(slot)));
            }
        }

        let first_slot = blocks.first_block_from(start)?.map(|(slot, _)| slot);
        let last_slot = blocks.last_block_slot_before(end)?;
        match (first_slot, last_slot) {
            (Some(first_slot), Some(last_slot)) if first_slot <= last_slot => Ok(Some(Self {
                first_slot,
                last_slot,
                min_height: blocks
                    .heights_at(first_slot)?
                    .into_iter()
                    .min()
                    .unwrap_or_default(),
                max_height: blocks
                    .heights_at(last_slot)?
                    .into_iter()
                    .max()
                    .unwrap_or(u32::MAX),
            })),
            _ => Ok(None),
        }
    }

    /// Whether global slot `slot` is in the range
    pub fn contains(&self, slot: u32) -> bool {
        (self.first_slot..=self.last_slot).contains(&slot)
    }
}

/// The first global slot with a block at or after `millis`, or `None` when
/// every block is earlier: a binary search for the least slot whose next
/// block is not earlier
fn first_slot_at_or_after(blocks: &impl BlocksBySlot, millis: i64) -> anyhow::Result<Option<u32>> {
    let (mut lo, mut hi) = (0, u32::MAX);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        match blocks.first_block_from(mid)? {
            Some((_, date)) if date < millis => lo = mid + 1,
            _ => hi = mid,
        }
    }

    Ok(blocks
        .first_block_from(lo)?
        .and_then(|(slot, date)| (date >= millis).then_some(slot)))
}

/// The global slot index
impl BlocksBySlot for IndexerStore {
    fn first_block_from(&self, slot: u32) -> anyhow::Result<Option<(u32, i64)>> {
        let Some((key, _)) = self
            .blocks_global_slot_iterator(IteratorMode::From(&slot.to_be_bytes(), Direction::Forward))
            .flatten()
            .next()
        else {
            return Ok(None);
        };
        let date = self
            .get_block_date_time(&state_hash_suffix(&key)?)?
            .unwrap_or_default();

        Ok(Some((block_u32_prefix_from_key(&key)?, date)))
    }

    fn last_block_slot_before(&self, end: Option<u32>) -> anyhow::Result<Option<u32>> {
        let entry = match end {
            None => self.blocks_global_slot_iterator(IteratorMode::End).flatten().next(),
            Some(0) => None,
            Some(end) => {
                // after every block at the slot before `end`
                let mut key = [u8::MAX; U32_LEN + StateHash::LEN];
                key[..U32_LEN].copy_from_slice(&(end - 1).to_be_bytes());

                self.blocks_global_slot_iterator(IteratorMode::From(&key, Direction::Reverse))
                    .flatten()
                    .next()
            }
        };

        entry.map(|(key, _)| block_u32_prefix_from_key(&key)).transpose()
    }

    fn heights_at(&self, slot: u32) -> anyhow::Result<Vec<u32>> {
        let mut heights = vec![];
        for (key, _) in self
            .blocks_global_slot_iterator(IteratorMode::From(&slot.to_be_bytes(), Direction::Forward))
            .flatten()
        {
            if block_u32_prefix_from_key(&key)? != slot {
                break;
            }
            if let Some(height) = self.get_block_height(&state_hash_suffix(&key)?)? {
                heights.push(height);
            }
        }

        Ok(heights)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Blocks by global slot: each block's height and date (millis)
    #[derive(Default)]
    struct Chain(BTreeMap<u32, Vec<(u32, i64)>>);

    impl Chain {
        fn block(mut self, slot: u32, height: u32, date: i64) -> Self {
            self.0.entry(slot).or_default().push((height, date));
            self
        }
    }

    impl BlocksBySlot for Chain {
        fn first_block_from(&self, slot: u32) -> anyhow::Result<Option<(u32, i64)>> {
            Ok(self
                .0
                .range(slot..)
                .next()
                .map(|(slot, blocks)| (*slot, blocks[0].1)))
        }

        fn last_block_slot_before(&self, end: Option<u32>) -> anyhow::Result<Option<u32>> {
            Ok(match end {
                None => self.0.keys().next_back().copied(),
                Some(end) => self.0.range(..end).next_back().map(|(slot, _)| *slot),
            })
        }

        fn heights_at(&self, slot: u32) -> anyhow::Result<Vec<u32>> {
            Ok(self
                .0
                .get(&slot)
                .map(|blocks| blocks.iter().map(|(height, _)| *height).collect())
                .unwrap_or_default())
        }
    }

    const MINUTE: i64 = 60_000;

    /// A chain across a hard fork:
    /// - before it, 3-minute slots from date 0: blocks at slots 2, 3, 5
    /// - after it, 90-second slots from minute 100 at slot 10: blocks at slots
    ///   10, 11, 14
    fn forked_chain() -> Chain {
        let before = |slot: u32| slot as i64 * 3 * MINUTE;
        let after = |slot: u32| 100 * MINUTE + (slot - 10) as i64 * 90_000;

        Chain::default()
            .block(2, 1, before(2))
            .block(3, 2, before(3))
            .block(5, 3, before(5))
            .block(10, 4, after(10))
            .block(11, 5, after(11))
            .block(14, 6, after(14))
    }

    fn slots(gt: Option<u32>, gte: Option<u32>, lt: Option<u32>, lte: Option<u32>) -> Bounds<u32> {
        Bounds { gt, gte, lt, lte }
    }

    fn dates(gt: Option<i64>, gte: Option<i64>, lt: Option<i64>, lte: Option<i64>) -> Bounds<i64> {
        Bounds { gt, gte, lt, lte }
    }

    /// The first and last slots of the range, if any
    fn find(slots: Bounds<u32>, dates: Bounds<i64>) -> Option<(u32, u32)> {
        SlotRange::find(&forked_chain(), slots, dates)
            .unwrap()
            .map(|range| (range.first_slot, range.last_slot))
    }

    #[test]
    fn no_bounds_cover_every_block() {
        assert_eq!(find(Bounds::default(), Bounds::default()), Some((2, 14)));
    }

    #[test]
    fn slot_bounds_snap_to_the_first_and_last_blocks_inside() {
        // gte 6 and lte 13 are empty slots
        assert_eq!(find(slots(None, Some(6), None, Some(13)), Bounds::default()), Some((10, 11)));
    }

    #[test]
    fn gt_and_lt_leave_out_their_own_slot() {
        assert_eq!(find(slots(Some(3), None, Some(14), None), Bounds::default()), Some((5, 11)));
    }

    #[test]
    fn gte_and_lte_keep_their_own_slot() {
        assert_eq!(find(slots(None, Some(3), None, Some(14)), Bounds::default()), Some((3, 14)));
    }

    #[test]
    fn the_tighter_of_two_bounds_on_one_side_applies() {
        // gt 3 beats gte 2, lt 11 beats lte 14
        assert_eq!(
            find(slots(Some(3), Some(2), Some(11), Some(14)), Bounds::default()),
            Some((5, 10))
        );
        // gte 5 beats gt 2, lte 10 beats lt 14
        assert_eq!(
            find(slots(Some(2), Some(5), Some(14), Some(10)), Bounds::default()),
            Some((5, 10))
        );
    }

    #[test]
    fn bounds_that_hold_no_block_find_nothing() {
        // between two blocks
        assert_eq!(find(slots(None, Some(6), None, Some(9)), Bounds::default()), None);
        // inverted
        assert_eq!(find(slots(None, Some(11), None, Some(10)), Bounds::default()), None);
        // after the last block
        assert_eq!(find(slots(None, Some(15), None, None), Bounds::default()), None);
        // before the first block
        assert_eq!(find(slots(None, None, Some(2), None), Bounds::default()), None);
        assert_eq!(find(slots(None, None, Some(0), None), Bounds::default()), None);
        // at the largest slot
        assert_eq!(find(slots(Some(u32::MAX), None, None, None), Bounds::default()), None);
    }

    #[test]
    fn a_date_bound_counts_the_blocks_from_the_start_of_their_slot() {
        let slot_11 = 100 * MINUTE + 90_000;

        // gte / lte keep a block dated exactly at the bound
        assert_eq!(find(Bounds::default(), dates(None, Some(slot_11), None, None)), Some((11, 14)));
        assert_eq!(find(Bounds::default(), dates(None, None, None, Some(slot_11))), Some((2, 11)));

        // gt / lt leave it out
        assert_eq!(find(Bounds::default(), dates(Some(slot_11), None, None, None)), Some((14, 14)));
        assert_eq!(find(Bounds::default(), dates(None, None, Some(slot_11), None)), Some((2, 10)));

        // a date inside a slot starts at the next block
        assert_eq!(
            find(Bounds::default(), dates(None, Some(slot_11 - 1), None, None)),
            Some((11, 14))
        );
        assert_eq!(
            find(Bounds::default(), dates(None, Some(slot_11 + 1), None, None)),
            Some((14, 14))
        );
    }

    #[test]
    fn date_bounds_hold_across_the_fork() {
        // minutes 9..=100: from the pre-fork slot 3 to the fork's first slot,
        // while 100 minutes are slot 33 in pre-fork 3-minute slots
        assert_eq!(
            find(Bounds::default(), dates(None, Some(9 * MINUTE), None, Some(100 * MINUTE))),
            Some((3, 10))
        );
        // the gap between the chains holds no block
        assert_eq!(
            find(Bounds::default(), dates(Some(15 * MINUTE), None, Some(100 * MINUTE), None)),
            None
        );
    }

    #[test]
    fn dates_past_either_end_of_the_chain() {
        let after_last = 200 * MINUTE;

        // starting after every block finds nothing
        assert_eq!(find(Bounds::default(), dates(None, Some(after_last), None, None)), None);
        // ending after every block ends at the last block
        assert_eq!(find(Bounds::default(), dates(None, None, Some(after_last), None)), Some((2, 14)));
        // ending before every block finds nothing
        assert_eq!(find(Bounds::default(), dates(None, None, None, Some(-1))), None);
        // starting before every block starts at the first block
        assert_eq!(find(Bounds::default(), dates(None, Some(-1), None, None)), Some((2, 14)));
    }

    #[test]
    fn slot_and_date_bounds_both_apply() {
        // slots 3..=14 and dates up to slot 10's
        assert_eq!(
            find(slots(None, Some(3), None, None), dates(None, None, None, Some(100 * MINUTE))),
            Some((3, 10))
        );
        // dates from minute 9 and slots up to 5
        assert_eq!(
            find(slots(None, None, None, Some(5)), dates(None, Some(9 * MINUTE), None, None)),
            Some((3, 5))
        );
        // from slot 10 and from minute 9: the later start, slot 10, applies
        assert_eq!(
            find(slots(None, Some(10), None, None), dates(None, Some(9 * MINUTE), None, None)),
            Some((10, 14))
        );
    }

    #[test]
    fn the_heights_are_of_the_blocks_at_the_first_and_last_slots() {
        // two blocks at slot 4 and at slot 6
        let chain = Chain::default()
            .block(4, 8, 0)
            .block(4, 7, 0)
            .block(6, 9, MINUTE)
            .block(6, 10, MINUTE);
        let range = SlotRange::find(&chain, Bounds::default(), Bounds::default()).unwrap();

        assert_eq!(
            range,
            Some(SlotRange {
                first_slot: 4,
                last_slot: 6,
                min_height: 7,
                max_height: 10,
            })
        );
    }

    #[test]
    fn a_range_contains_the_slots_from_its_first_to_its_last() {
        let range = SlotRange {
            first_slot: 3,
            last_slot: 10,
            min_height: 2,
            max_height: 4,
        };

        assert!(!range.contains(2));
        assert!(range.contains(3));
        assert!(range.contains(6));
        assert!(range.contains(10));
        assert!(!range.contains(11));
    }
}
