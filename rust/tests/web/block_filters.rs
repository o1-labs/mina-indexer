//! `block`, `blocks` and `blocksCount` take the archive-node-api's whole block
//! filter schema but apply only some of its filters. Each filter they apply
//! must find a block it describes; any other must be refused, not ignored.

use super::counts::{schema, IndexerSchema};
use async_graphql::{Request, Variables};
use serde_json::{json, Value};

const BLOCK: &str = "query ($query: BlockQueryInput) {
    block(query: $query) { stateHash }
}";

const BLOCKS: &str = "query ($query: BlockQueryInput) {
    blocks(query: $query, limit: 1000) { stateHash }
}";

const COUNT: &str = "query ($query: BlockQueryInput) { blocksCount(query: $query) }";

/// The response's errors and data for `request` with `filter` as `$query`
async fn run(schema: &IndexerSchema, request: &str, filter: &Value) -> (Vec<String>, Value) {
    let variables = Variables::from_json(json!({ "query": filter }));
    let response = schema
        .execute(Request::new(request).variables(variables))
        .await;
    let errors = response.errors.iter().map(|e| e.message.clone()).collect();
    (errors, response.data.into_json().unwrap())
}

#[tokio::test]
async fn each_applied_block_filter_finds_the_block_it_describes() -> anyhow::Result<()> {
    let (_store_dir, schema) = schema().await?;
    let (errors, data) = run(
        &schema,
        "{ blocks(query: { canonical: true }, limit: 1) {
            stateHash blockHeight genesisStateHash dateTime creator coinbaseReceiver
            winner canonical
            protocolState { consensusState { epoch slot slotSinceGenesis } }
        } }",
        &Value::Null,
    )
    .await;
    assert!(errors.is_empty(), "{errors:?}");

    let block = &data["blocks"][0];
    let state_hash = &block["stateHash"];
    let height = block["blockHeight"].as_u64().unwrap();
    let consensus = &block["protocolState"]["consensusState"];
    let slot = consensus["slotSinceGenesis"].as_u64().unwrap();

    let filters = [
        json!({ "canonical": true }),
        json!({ "inBestChain": true }),
        json!({ "stateHash": state_hash }),
        json!({ "blockHeight": height }),
        json!({ "blockHeight_gt": height - 1, "blockHeight_lt": height + 1 }),
        json!({ "blockHeight_gte": height, "blockHeight_lte": height }),
        json!({ "global_slot_since_genesis": slot }),
        json!({ "genesisStateHash": block["genesisStateHash"] }),
        json!({ "blockStakeWinner": block["winner"] }),
        json!({ "dateTime_gte": block["dateTime"] }),
        json!({ "creatorAccount": { "publicKey": block["creator"] } }),
        json!({ "coinbaseReceiver": { "public_key": block["coinbaseReceiver"] } }),
        json!({ "protocolState": { "consensusState": {
            "epoch": consensus["epoch"],
            "slot": consensus["slot"],
            "slotSinceGenesis": slot,
        } } }),
        json!({ "protocolState": { "consensusState": {
            "slotSinceGenesis_gt": slot - 1,
            "slotSinceGenesis_lt": slot + 1,
        } } }),
        json!({ "protocolState": { "consensusState": {
            "slotSinceGenesis_gte": slot,
            "slotSinceGenesis_lte": slot,
        } } }),
        json!({ "and": [{ "canonical": true }, { "blockHeight": height }] }),
        json!({ "or": [{ "stateHash": state_hash }, { "blockHeight": 0 }] }),
        // a null filter is not set
        json!({ "stateHash": state_hash, "protocolState": null }),
    ];

    for filter in filters {
        let (errors, data) = run(&schema, BLOCKS, &filter).await;
        assert!(errors.is_empty(), "{filter}: {errors:?}");
        let found = data["blocks"].as_array().unwrap();
        assert!(
            found.iter().any(|b| b["stateHash"] == *state_hash),
            "{filter} does not find {state_hash}"
        );
    }

    // answers with a count of block producers, not with blocks
    let (errors, _) = run(
        &schema,
        BLOCKS,
        &json!({ "unique_block_producers_last_n_blocks": 10 }),
    )
    .await;
    assert!(errors.is_empty(), "{errors:?}");
    Ok(())
}

#[tokio::test]
async fn block_filters_that_are_not_applied_are_refused() -> anyhow::Result<()> {
    let (_store_dir, schema) = schema().await?;
    let hash = "jwFzmyfM7YCNbW3fTVbEgBLjLjV1Rr9FvYDq6pnRYUTyRgGzLd2";

    for (filter, path) in [
        (
            json!({ "protocolState": { "blockchainState": { "snarkedLedgerHash": hash } } }),
            "protocolState.blockchainState",
        ),
        (
            json!({ "protocolState": { "consensusState": {
                "nextEpochData": { "ledger": { "hash": hash } }
            } } }),
            "protocolState.consensusState.nextEpochData",
        ),
        (
            json!({ "protocolState": { "consensusState": { "epochGte": 1 } } }),
            "protocolState.consensusState.epochGte",
        ),
        (
            json!({ "protocolState": { "consensusState": { "or": [{ "epoch": 1 }] } } }),
            "protocolState.consensusState.or",
        ),
        (
            json!({ "creatorAccount": { "and": [{ "publicKey": "B62q" }] } }),
            "creatorAccount.and",
        ),
        // inside a conjunction of whole queries
        (
            json!({ "and": [{ "canonical": true }, {
                "protocolState": { "previousStateHash": "3N" }
            }] }),
            "protocolState.previousStateHash",
        ),
    ] {
        for request in [BLOCK, BLOCKS, COUNT] {
            let (errors, _) = run(&schema, request, &filter).await;
            assert!(
                errors.len() == 1 && errors[0].contains(&format!("Unsupported block filter: {path}")),
                "{filter}: {errors:?}"
            );
        }
    }
    Ok(())
}
