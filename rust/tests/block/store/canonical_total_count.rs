use crate::helpers::{state::*, store::*};
use mina_indexer::{
    block::{parser::BlockParser, store::BlockStore},
    canonicity::{store::CanonicityStore, Canonicity},
    constants::HARDFORK_GENESIS_BLOCKCHAIN_LENGTH,
    utility::store::common::state_hash_suffix,
};
use speedb::IteratorMode;
use std::path::PathBuf;

/// The store is rooted at the hardfork genesis block (height 359605), so the
/// canonical total is the number of canonical blocks, not the best block height
#[tokio::test]
async fn hardfork() -> anyhow::Result<()> {
    let store_dir = setup_new_db_dir("canonical-total-count-hardfork")?;
    let block_dir = PathBuf::from("./tests/data/hardfork");

    let mut state = hardfork_genesis_state(store_dir.as_ref())?;
    let mut bp = BlockParser::new_testing(&block_dir)?;

    // ingest the blocks
    state.add_blocks(&mut bp).await?;

    let store = state.indexer_store.as_ref().unwrap();

    // count the canonical blocks one by one
    let mut num_blocks = 0;
    let mut num_canonical_blocks = 0;

    for (key, _) in store.blocks_height_iterator(IteratorMode::Start).flatten() {
        let state_hash = state_hash_suffix(&key)?;

        num_blocks += 1;
        if store.get_block_canonicity(&state_hash)? == Some(Canonicity::Canonical) {
            num_canonical_blocks += 1;
        }
    }

    assert_eq!(num_blocks, 20);
    assert_eq!(num_canonical_blocks, 13);

    assert_eq!(
        store.get_canonical_root_height()?,
        Some(HARDFORK_GENESIS_BLOCKCHAIN_LENGTH)
    );
    assert_eq!(store.get_best_block_height()?, Some(359617));

    assert_eq!(
        store.get_block_production_canonical_total_count()?,
        num_canonical_blocks
    );

    // the epoch count is a counter, it never depended on the block height
    assert_eq!(
        store.get_block_production_canonical_epoch_count(None, None)?,
        num_canonical_blocks
    );

    Ok(())
}
