//! Synthetic chains for witness tree tests: blocks copied from one fixture
//! with their hash, parent and length rewritten, so a test can build any
//! shape of chain, thousands of blocks long, without a database.

use mina_indexer::{
    base::{blockchain_length::BlockchainLength, state_hash::StateHash},
    block::precomputed::{CurrencyEncoding, PcbVersion, PrecomputedBlock},
    state::IndexerState,
};
use std::path::PathBuf;

/// Any V2 block will do: only its hash, parent and length are rewritten.
const TEMPLATE: &str =
    "./tests/data/devnet/devnet-546365-3NLP4wdhHVC6iPJPui2yZhL2BWbLMMqJNyBBVzYTpYvp7HP878Bd.json";

/// A 52-character state hash. Main chain hashes use the largest tag, so the
/// main chain wins every tie with a side block of the same length.
pub fn hash(tag: char, n: u32) -> StateHash {
    format!("3N{tag}{n:049}").into()
}

/// The hash of the main chain block at `length`
pub fn main_hash(length: u32) -> StateHash {
    hash('M', length)
}

/// A witness tree rooted at a main chain block, fed synthetic blocks
pub struct SyntheticChain {
    template: PrecomputedBlock,
    pub state: IndexerState,
    /// Length of the block the tree was rooted at
    pub root_length: u32,
}

impl SyntheticChain {
    /// Roots a witness tree with transition frontier length `k`. Keep `k` at
    /// least the canonical threshold (10), so the canonical root stays in the
    /// tree when it is pruned.
    pub fn new(k: u32) -> anyhow::Result<Self> {
        let template = PrecomputedBlock::parse_file(
            &PathBuf::from(TEMPLATE),
            PcbVersion::V2(CurrencyEncoding::DecimalMina),
        )?;
        let root_length = template.blockchain_length();
        let root = make(&template, root_length, main_hash(root_length), hash('X', 0));
        let state = IndexerState::new_testing(&root, 0, None, None, Some((k, 1, u32::MAX)), false)?;

        Ok(Self {
            template,
            state,
            root_length,
        })
    }

    /// Adds a block to the witness tree
    pub fn add(
        &mut self,
        length: u32,
        state_hash: StateHash,
        parent: StateHash,
    ) -> anyhow::Result<()> {
        let block = make(&self.template, length, state_hash, parent);
        self.state.add_block_to_witness_tree(&block, true, true)?;
        Ok(())
    }

    /// Adds the main chain block `n` above the root, returning its length
    pub fn add_main(&mut self, n: u32) -> anyhow::Result<u32> {
        let length = self.root_length + n;
        self.add(length, main_hash(length), main_hash(length - 1))?;
        Ok(length)
    }

    /// Whether the root branch or a dangling branch holds the block
    pub fn in_tree(&self, state_hash: &StateHash) -> bool {
        self.state.root_branch.node_id(state_hash).is_some()
            || self
                .state
                .dangling_branches
                .iter()
                .any(|branch| branch.node_id(state_hash).is_some())
    }
}

fn make(
    template: &PrecomputedBlock,
    length: u32,
    state_hash: StateHash,
    parent: StateHash,
) -> PrecomputedBlock {
    let mut block = template.clone();
    match &mut block {
        PrecomputedBlock::V2(v2) => {
            v2.state_hash = state_hash;
            v2.blockchain_length = BlockchainLength(length);
            v2.protocol_state.previous_state_hash = parent;
        }
        PrecomputedBlock::V1(_) => unreachable!("the template is a V2 block"),
    }
    block
}
