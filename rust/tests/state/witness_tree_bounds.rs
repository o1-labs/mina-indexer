//! The witness tree lives as long as the indexer runs, so what it keeps must be
//! bounded by its own depth, not grow with the number of blocks it has seen.
//!
//! Each test drives a long chain through the tree, adds one kind of side block
//! on the way, and checks two things at the end:
//! - every ledger diff in `diffs_map` belongs to a block still in the tree;
//! - every dangling branch can still join the root branch, i.e. its root is
//!   above the root branch's root (a block at or below it is rejected).

use crate::helpers::witness_tree::{hash, main_hash, SyntheticChain};
use mina_indexer::base::state_hash::StateHash;

/// Transition frontier length
const K: u32 = 20;

/// Main chain blocks added on top of the root: enough for several prunes
/// (one each time the root branch is `prune_interval * K` = 200 high).
const MAIN_BLOCKS: u32 = 1000;

/// A side block is added every this many main blocks.
const EVERY: u32 = 10;

/// The witness tree holds nothing it can no longer use
fn assert_bounded(chain: &SyntheticChain) {
    let state = &chain.state;
    let root_length = state.root_branch.root_block().blockchain_length;
    let tip_length = state.best_tip_block().blockchain_length;

    assert_eq!(
        tip_length,
        chain.root_length + MAIN_BLOCKS,
        "the main chain is the best chain"
    );

    let stuck: Vec<u32> = state
        .dangling_branches
        .iter()
        .map(|branch| branch.root_block().blockchain_length)
        .filter(|length| *length <= root_length)
        .collect();
    assert!(
        stuck.is_empty(),
        "{} of {} dangling branches can never join the root branch (rooted at \
         length {root_length}); their roots are at {stuck:?}",
        stuck.len(),
        state.dangling_branches.len(),
    );

    let orphaned = state
        .diffs_map
        .keys()
        .filter(|state_hash| !chain.in_tree(state_hash))
        .count();
    assert_eq!(
        orphaned,
        0,
        "{orphaned} of {} ledger diffs belong to blocks no longer in the witness tree \
         (root branch: {} blocks, root length {root_length}, tip length {tip_length})",
        state.diffs_map.len(),
        state.root_branch.len(),
    );
}

/// A block whose parent never arrives starts a dangling branch. Once the root
/// branch is pruned past the block's height, its parent would be rejected as
/// too low, so the branch can never join and must be dropped with its diffs.
#[test]
fn dangling_branches_that_can_never_join_are_dropped() -> anyhow::Result<()> {
    let mut chain = SyntheticChain::new(K)?;

    for n in 1..=MAIN_BLOCKS {
        let length = chain.add_main(n)?;

        if n % EVERY == 0 {
            chain.add(length, hash('D', n), hash('P', n))?;
        }
    }

    assert_bounded(&chain);
    Ok(())
}

/// A fork block can arrive after the canonical root has passed its height,
/// e.g. when the fetcher backfills an old height. It joins the root branch
/// below the canonical root, where the canonical diff pruning never looks.
#[test]
fn late_fork_blocks_do_not_keep_their_diffs() -> anyhow::Result<()> {
    let mut chain = SyntheticChain::new(K)?;

    for n in 1..=MAIN_BLOCKS {
        let length = chain.add_main(n)?;

        // 15 below the tip: below the canonical root (10 below), above the
        // root branch's root (at least K below)
        if n % EVERY == 0 && n > 15 {
            chain.add(length - 14, hash('L', n), main_hash(length - 15))?;
        }
    }

    assert_bounded(&chain);
    Ok(())
}

/// A fork that grows alongside the main chain for a while and then stops. The
/// canonical root passes the fork point while the fork's upper blocks are
/// still above it; the next canonical update starts above the fork point and
/// never visits them again.
#[test]
fn abandoned_forks_do_not_keep_their_diffs() -> anyhow::Result<()> {
    const FORK_LENGTH: u32 = 30;
    let mut chain = SyntheticChain::new(K)?;
    let mut fork: Option<(u32, StateHash)> = None;

    for n in 1..=MAIN_BLOCKS {
        let length = chain.add_main(n)?;

        // start a fork off the main chain every 100 blocks
        if n % 100 == 0 && n + FORK_LENGTH < MAIN_BLOCKS {
            fork = Some((n, main_hash(length - 1)));
        }

        // grow it one block per main block, FORK_LENGTH blocks long
        if let Some((start, parent)) = fork.take() {
            if n < start + FORK_LENGTH {
                let state_hash = hash('F', n);
                chain.add(length, state_hash.clone(), parent)?;
                fork = Some((start, state_hash));
            }
        }
    }

    assert_bounded(&chain);
    Ok(())
}
