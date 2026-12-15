//! The count queries (`blocksCount`, `transactionsCount`, `snarksCount`,
//! `internalCommandsCount`) against a store built from the hardfork fixture
//! blocks, which hold forks, user and zkApp commands, snarks and internal
//! commands.

use crate::helpers::{state::hardfork_genesis_state, store::*};
use async_graphql::{EmptyMutation, EmptySubscription, Request, Schema, Variables};
use mina_indexer::{
    block::parser::BlockParser,
    constants::GRAPHQL_MAX_PAGE_SIZE,
    web::graphql::{build_schema, rows::ScanTimeLimit, Root},
};
use serde_json::{json, Value};
use std::{path::PathBuf, time::Duration};

pub(super) type IndexerSchema = Schema<Root, EmptyMutation, EmptySubscription>;

/// A list query and its count query. Each takes its filter in the `$query`
/// variable and answers under the same alias, so one helper runs all four.
struct Queries {
    name: &'static str,
    count: &'static str,
    list: &'static str,
}

const QUERIES: [Queries; 4] = [
    Queries {
        name: "blocks",
        count: "query ($query: BlockQueryInput) { count: blocksCount(query: $query) }",
        list: "query ($query: BlockQueryInput, $limit: Int!, $offset: Int!) {
            rows: blocks(query: $query, limit: $limit, offset: $offset) { stateHash }
        }",
    },
    Queries {
        name: "transactions",
        count: "query ($query: TransactionQueryInput) { count: transactionsCount(query: $query) }",
        list: "query ($query: TransactionQueryInput, $limit: Int!, $offset: Int!) {
            rows: transactions(query: $query, limit: $limit, offset: $offset) { hash }
        }",
    },
    Queries {
        name: "snarks",
        count: "query ($query: SnarkQueryInput) { count: snarksCount(query: $query) }",
        list: "query ($query: SnarkQueryInput, $limit: Int!, $offset: Int!) {
            rows: snarks(query: $query, limit: $limit, offset: $offset) { fee }
        }",
    },
    Queries {
        name: "internal commands",
        count: "query ($query: InternalCommandQueryInput) {
            count: internalCommandsCount(query: $query)
        }",
        list: "query ($query: InternalCommandQueryInput, $limit: Int!, $offset: Int!) {
            rows: internalCommands(query: $query, limit: $limit, offset: $offset) { fee }
        }",
    },
];

/// The values of `$query`: no filter, and one filter that each of the four
/// queries takes, `[all, canonical, not canonical]`
fn filters() -> [Value; 3] {
    [
        Value::Null,
        json!({ "canonical": true }),
        json!({ "canonical": false }),
    ]
}

pub(super) async fn schema() -> anyhow::Result<(tempfile::TempDir, IndexerSchema)> {
    let store_dir = setup_new_db_dir("graphql-counts")?;
    let mut state = hardfork_genesis_state(store_dir.path())?;
    let mut bp = BlockParser::new_testing(&PathBuf::from("./tests/data/hardfork"))?;
    state.add_blocks(&mut bp).await?;

    // the default execution timeout
    let store = state.indexer_store.unwrap();
    Ok((store_dir, build_schema(store, 0, 0, 30, false)))
}

pub(super) async fn data(schema: &IndexerSchema, request: Request) -> anyhow::Result<serde_json::Value> {
    let response = schema.execute(request).await;
    anyhow::ensure!(response.errors.is_empty(), "{:?}", response.errors);
    Ok(response.data.into_json()?)
}

async fn count(schema: &IndexerSchema, queries: &Queries, filter: &Value) -> anyhow::Result<u64> {
    let variables = Variables::from_json(json!({ "query": filter }));
    let data = data(schema, Request::new(queries.count).variables(variables)).await?;
    Ok(data["count"].as_u64().unwrap())
}

/// The number of rows the list query returns, read page by page
async fn list_len(
    schema: &IndexerSchema,
    queries: &Queries,
    filter: &Value,
) -> anyhow::Result<u64> {
    let mut len = 0;
    loop {
        let variables = Variables::from_json(json!({
            "query": filter,
            "limit": GRAPHQL_MAX_PAGE_SIZE,
            "offset": len,
        }));
        let data = data(schema, Request::new(queries.list).variables(variables)).await?;
        let page = data["rows"].as_array().unwrap().len() as u64;

        len += page;
        if page < GRAPHQL_MAX_PAGE_SIZE as u64 {
            return Ok(len);
        }
    }
}

#[tokio::test]
async fn a_count_is_the_length_of_its_list() -> anyhow::Result<()> {
    let (_store_dir, schema) = schema().await?;

    for queries in &QUERIES {
        let name = queries.name;
        let mut counts = [0; 3];
        for (counted, filter) in counts.iter_mut().zip(filters()) {
            *counted = count(&schema, queries, &filter).await?;
            let listed = list_len(&schema, queries, &filter).await?;

            assert_eq!(*counted, listed, "{name}, filter {filter}");
        }

        // the count with no filter is read from a counter of the store, and
        // the other two are scans: they must add up to it
        let [all, canonical, not_canonical] = counts;
        assert!(all > 0, "{name}: the fixture has no rows");
        assert_eq!(all, canonical + not_canonical, "{name}");
    }

    // the fixture has blocks on the canonical chain and on forks
    let [all, canonical, _] = filters();
    let canonical = count(&schema, &QUERIES[0], &canonical).await?;
    let all = count(&schema, &QUERIES[0], &all).await?;
    assert!(0 < canonical && canonical < all, "{canonical} of {all} blocks");

    Ok(())
}

#[tokio::test]
async fn a_scan_past_the_time_limit_stops_with_an_error() -> anyhow::Result<()> {
    let (_store_dir, schema) = schema().await?;

    // a filter makes each query scan, and no scan fits a zero time limit
    let variables = json!({ "query": { "canonical": true }, "limit": 100, "offset": 0 });

    for query in QUERIES.iter().flat_map(|queries| [queries.count, queries.list]) {
        let request = Request::new(query)
            .variables(Variables::from_json(variables.clone()))
            .data(ScanTimeLimit(Duration::ZERO));
        let response = schema.execute(request).await;

        assert_eq!(response.errors.len(), 1, "{query}: {:?}", response.errors);
        assert!(
            response.errors[0].message.contains("execution timeout"),
            "{query}: {}",
            response.errors[0].message
        );
    }

    Ok(())
}
