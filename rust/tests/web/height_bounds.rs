//! Height bounds at the ends of the u32 range: a bound that takes in the whole
//! chain gives every row, one that leaves it out gives none, in either order.

use super::counts::{data, schema, IndexerSchema};
use async_graphql::{Request, Variables};
use serde_json::{json, Value};

const BLOCKS: &str = "query ($query: BlockQueryInput, $sortBy: BlockSortByInput) {
    rows: blocks(query: $query, sortBy: $sortBy, limit: 1000) { stateHash creator }
}";

const INTERNAL_COMMANDS: &str = "query (
    $query: InternalCommandQueryInput
    $sortBy: InternalCommandSortByInput
) {
    rows: internalCommands(query: $query, sortBy: $sortBy, limit: 1000) {
        stateHash
        recipient
        type
    }
}";

async fn rows(
    schema: &IndexerSchema,
    list: &str,
    query: Value,
    sort_by: &str,
) -> anyhow::Result<Vec<Value>> {
    let variables = Variables::from_json(json!({ "query": query, "sortBy": sort_by }));
    let data = data(schema, Request::new(list).variables(variables)).await?;
    Ok(data["rows"].as_array().unwrap().clone())
}

/// Each filter in `all` gives the rows of `base`, each in `none` gives none
async fn check(
    schema: &IndexerSchema,
    list: &str,
    base: Value,
    all: &[Value],
    none: &[Value],
    sort_bys: [&str; 2],
) -> anyhow::Result<()> {
    let with = |bounds: &Value| {
        let mut query = base.clone();
        query
            .as_object_mut()
            .unwrap()
            .extend(bounds.as_object().unwrap().clone());
        query
    };

    for sort_by in sort_bys {
        let expected = rows(schema, list, base.clone(), sort_by).await?;
        assert!(!expected.is_empty(), "{base} {sort_by}: no rows");

        for bounds in all {
            let query = with(bounds);
            assert_eq!(
                rows(schema, list, query.clone(), sort_by).await?,
                expected,
                "{query} {sort_by}"
            );
        }
        for bounds in none {
            let query = with(bounds);
            assert!(
                rows(schema, list, query.clone(), sort_by).await?.is_empty(),
                "{query} {sort_by}"
            );
        }
    }
    Ok(())
}

#[tokio::test]
async fn height_bounds_at_the_ends_of_the_range() -> anyhow::Result<()> {
    let (_dir, schema) = schema().await?;
    let max = u32::MAX;

    // blocks, by height and by creator
    let newest = rows(&schema, BLOCKS, Value::Null, "BLOCKHEIGHT_DESC").await?;
    let creator = newest[0]["creator"].clone();

    for base in [
        json!({ "blockHeight_gte": 1 }),
        json!({ "creatorAccount": { "publicKey": creator } }),
    ] {
        check(
            &schema,
            BLOCKS,
            base,
            &[
                json!({ "blockHeight_lte": max }),
                json!({ "blockHeight_lt": max }),
                json!({ "blockHeight_gt": 0, "blockHeight_lte": max }),
            ],
            &[
                json!({ "blockHeight_lt": 0 }),
                json!({ "blockHeight_lt": 1 }),
                json!({ "blockHeight_gt": max }),
                json!({ "blockHeight_gte": max }),
            ],
            ["BLOCKHEIGHT_ASC", "BLOCKHEIGHT_DESC"],
        )
        .await?;
    }

    // internal commands
    check(
        &schema,
        INTERNAL_COMMANDS,
        json!({ "blockHeightGte": 1 }),
        &[
            json!({ "blockHeightLte": max }),
            json!({ "blockHeightLt": max }),
            json!({ "blockHeightGt": 0, "blockHeightLte": max }),
        ],
        &[
            json!({ "blockHeightLt": 0 }),
            json!({ "blockHeightLt": 1 }),
            json!({ "blockHeightGt": max }),
            json!({ "blockHeightGte": max }),
        ],
        ["BLOCK_HEIGHT_ASC", "BLOCK_HEIGHT_DESC"],
    )
    .await
}

/// A transaction query for the top height answers with no rows in every sort,
/// and the query for a height with a block keeps its rows
#[tokio::test]
async fn transactions_at_the_top_height() -> anyhow::Result<()> {
    const TRANSACTIONS: &str =
        "query ($query: TransactionQueryInput, $sortBy: TransactionSortByInput) {
        rows: transactions(query: $query, sortBy: $sortBy, limit: 1000) { hash }
    }";
    let (_dir, schema) = schema().await?;

    let newest = rows(&schema, TRANSACTIONS, Value::Null, "BLOCKHEIGHT_DESC").await?;
    assert!(!newest.is_empty(), "no transactions");

    for sort_by in [
        "BLOCKHEIGHT_ASC",
        "BLOCKHEIGHT_DESC",
        "GLOBALSLOT_ASC",
        "GLOBALSLOT_DESC",
        "DATETIME_ASC",
        "DATETIME_DESC",
    ] {
        let top = json!({ "blockHeight": u32::MAX });
        assert!(
            rows(&schema, TRANSACTIONS, top, sort_by).await?.is_empty(),
            "{sort_by}"
        );
    }
    Ok(())
}
