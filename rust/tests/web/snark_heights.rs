//! `snarks` with block height bounds walks the heights between the bounds. The
//! bounds may be anything from 0 to u32::MAX: past the chain they match no
//! block, and they never make the query collect every height up to them.

use super::counts::{schema, IndexerSchema};
use async_graphql::{Request, Variables};
use serde_json::{json, Value};

const SNARKS: &str = "query ($query: SnarkQueryInput, $sortBy: SnarkSortByInput) {
    snarks(query: $query, sortBy: $sortBy, limit: 1000) { fee block { stateHash } }
}";

/// The snarks `filter` finds, in the order `sort_by` gives
async fn snarks(schema: &IndexerSchema, filter: Value, sort_by: &str) -> Vec<Value> {
    let variables = Variables::from_json(json!({ "query": filter, "sortBy": sort_by }));
    let response = schema
        .execute(Request::new(SNARKS).variables(variables))
        .await;
    assert!(
        response.errors.is_empty(),
        "{filter}: {:?}",
        response.errors
    );
    let data = response.data.into_json().unwrap();
    data["snarks"].as_array().unwrap().to_owned()
}

#[tokio::test]
async fn height_bounds_past_the_chain() -> anyhow::Result<()> {
    let (_dir, schema) = schema().await?;

    for sort_by in ["BLOCKHEIGHT_ASC", "BLOCKHEIGHT_DESC"] {
        // every snark is between height 1 and u32::MAX
        let all = snarks(&schema, json!({ "blockHeight_gte": 1 }), sort_by).await;
        assert!(!all.is_empty(), "the fixture holds snarks");

        for filter in [
            json!({ "blockHeight_lte": u32::MAX }),
            json!({ "blockHeight_lt": u32::MAX }),
            json!({ "blockHeight_gte": 0 }),
            json!({ "blockHeight_gt": 0 }),
            json!({ "blockHeight_gte": 0, "blockHeight_lte": u32::MAX }),
        ] {
            assert_eq!(
                snarks(&schema, filter.clone(), sort_by).await,
                all,
                "{filter}"
            );
        }

        // and none is below 1 or above u32::MAX
        for filter in [
            json!({ "blockHeight_lt": 0 }),
            json!({ "blockHeight_lte": 0 }),
            json!({ "blockHeight_lt": 1 }),
            json!({ "blockHeight_gt": u32::MAX }),
            json!({ "blockHeight_gte": u32::MAX }),
        ] {
            assert!(
                snarks(&schema, filter.clone(), sort_by).await.is_empty(),
                "{filter}"
            );
        }
    }
    Ok(())
}
