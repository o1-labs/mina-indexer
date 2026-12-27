//! `internalCommands` answers from one of four handlers, chosen by the shape
//! of the filter: one block, a height or height range, a recipient, or the
//! default scan. Each must page, order and count the same rows.

use super::counts::{data, schema, IndexerSchema};
use async_graphql::{Request, Variables};
use serde_json::{json, Value};

const LIST: &str = "query (
    $query: InternalCommandQueryInput
    $sortBy: InternalCommandSortByInput
    $limit: Int!
    $offset: Int!
) {
    rows: internalCommands(query: $query, sortBy: $sortBy, limit: $limit, offset: $offset) {
        stateHash
        blockHeight
        recipient
        type
        fee
    }
}";

const COUNT: &str = "query ($query: InternalCommandQueryInput) {
    count: internalCommandsCount(query: $query)
}";

/// More rows than the fixture holds
const ALL: usize = 1000;

async fn list(
    schema: &IndexerSchema,
    filter: &Value,
    sort_by: &str,
    limit: usize,
    offset: usize,
) -> anyhow::Result<Vec<Value>> {
    let variables = Variables::from_json(json!({
        "query": filter,
        "sortBy": sort_by,
        "limit": limit,
        "offset": offset,
    }));
    let data = data(schema, Request::new(LIST).variables(variables)).await?;
    Ok(data["rows"].as_array().unwrap().clone())
}

fn heights(rows: &[Value]) -> Vec<u64> {
    rows.iter()
        .map(|row| row["blockHeight"].as_u64().unwrap())
        .collect()
}

/// The rows in an order that does not depend on the query's
fn sorted(rows: &[Value]) -> Vec<String> {
    let mut rows: Vec<_> = rows.iter().map(Value::to_string).collect();
    rows.sort();
    rows
}

#[tokio::test]
async fn each_handler_pages_orders_and_counts_the_same_rows() -> anyhow::Result<()> {
    let (_store_dir, schema) = schema().await?;

    // a block, a recipient and a height range that the fixture has rows for
    let all = list(&schema, &Value::Null, "BLOCK_HEIGHT_DESC", ALL, 0).await?;
    let all_heights = heights(&all);
    let (highest, lowest) = (all_heights[0], all_heights[all_heights.len() - 1]);
    assert!(lowest + 2 < highest, "heights {lowest} to {highest}");

    let filters = [
        // the default scan
        json!({ "canonical": true }),
        // one block
        json!({ "blockStateHash": { "stateHash": all[0]["stateHash"] } }),
        // a height range
        json!({ "blockHeightGt": lowest, "blockHeightLte": highest - 1 }),
        // one height
        json!({ "blockHeight": all_heights[all_heights.len() / 2] }),
        // a recipient
        json!({ "recipient": all[0]["recipient"] }),
    ];

    for filter in filters {
        let descending = list(&schema, &filter, "BLOCK_HEIGHT_DESC", ALL, 0).await?;
        assert!(!descending.is_empty(), "{filter}: no rows");
        assert!(descending.len() < all.len(), "{filter}: every row");

        // the count
        let variables = Variables::from_json(json!({ "query": filter }));
        let counted = data(&schema, Request::new(COUNT).variables(variables)).await?;
        assert_eq!(
            counted["count"].as_u64(),
            Some(descending.len() as u64),
            "{filter}"
        );

        // pages of two, put together, are the list
        let mut paged = vec![];
        loop {
            let page = list(&schema, &filter, "BLOCK_HEIGHT_DESC", 2, paged.len()).await?;
            assert!(page.len() <= 2, "{filter}: a page of {}", page.len());

            if page.is_empty() {
                break;
            }
            paged.extend(page);
        }
        assert_eq!(paged, descending, "{filter}");

        // each order holds the same rows, by height
        let ascending = list(&schema, &filter, "BLOCK_HEIGHT_ASC", ALL, 0).await?;
        assert_eq!(sorted(&ascending), sorted(&descending), "{filter}");
        assert!(heights(&descending).is_sorted_by(|a, b| a >= b), "{filter}");
        assert!(heights(&ascending).is_sorted_by(|a, b| a <= b), "{filter}");
    }

    Ok(())
}
