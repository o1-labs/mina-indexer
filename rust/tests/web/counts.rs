//! The count queries (`blocksCount`, `transactionsCount`, `snarksCount`,
//! `internalCommandsCount`) against a store built from the hardfork fixture
//! blocks, which hold forks, user and zkApp commands, snarks and internal
//! commands.

use crate::helpers::{state::hardfork_genesis_state, store::*};
use async_graphql::{EmptyMutation, EmptySubscription, Request, Schema};
use mina_indexer::{
    block::parser::BlockParser,
    constants::GRAPHQL_MAX_PAGE_SIZE,
    web::graphql::{build_schema, rows::ScanTimeLimit, Root},
};
use std::{path::PathBuf, time::Duration};

type IndexerSchema = Schema<Root, EmptyMutation, EmptySubscription>;

/// `(count query, list query, a field of the list's rows)`
const QUERIES: [(&str, &str, &str); 4] = [
    ("blocksCount", "blocks", "stateHash"),
    ("transactionsCount", "transactions", "hash"),
    ("snarksCount", "snarks", "fee"),
    ("internalCommandsCount", "internalCommands", "fee"),
];

/// No filter, and one filter that each of the four queries takes
const FILTERS: [&str; 3] = ["", "query: {canonical: true}", "query: {canonical: false}"];

async fn schema() -> anyhow::Result<(tempfile::TempDir, IndexerSchema)> {
    let store_dir = setup_new_db_dir("graphql-counts")?;
    let mut state = hardfork_genesis_state(store_dir.path())?;
    let mut bp = BlockParser::new_testing(&PathBuf::from("./tests/data/hardfork"))?;
    state.add_blocks(&mut bp).await?;

    // the default execution timeout
    let store = state.indexer_store.unwrap();
    Ok((store_dir, build_schema(store, 0, 0, 30, false)))
}

async fn data(schema: &IndexerSchema, request: Request) -> anyhow::Result<serde_json::Value> {
    let response = schema.execute(request).await;
    anyhow::ensure!(response.errors.is_empty(), "{:?}", response.errors);
    Ok(response.data.into_json()?)
}

async fn count(schema: &IndexerSchema, field: &str, filter: &str) -> anyhow::Result<u64> {
    let args = if filter.is_empty() {
        String::new()
    } else {
        format!("({filter})")
    };
    let data = data(schema, Request::new(format!("{{ {field}{args} }}"))).await?;
    Ok(data[field].as_u64().unwrap())
}

/// The number of rows the list query returns, read page by page
async fn list_len(
    schema: &IndexerSchema,
    field: &str,
    row_field: &str,
    filter: &str,
) -> anyhow::Result<u64> {
    let mut len = 0;
    loop {
        let sep = if filter.is_empty() { "" } else { ", " };
        let query = format!(
            "{{ {field}({filter}{sep}limit: {GRAPHQL_MAX_PAGE_SIZE}, offset: {len}) {{ {row_field} }} }}"
        );
        let data = data(schema, Request::new(query)).await?;
        let page = data[field].as_array().unwrap().len() as u64;

        len += page;
        if page < GRAPHQL_MAX_PAGE_SIZE as u64 {
            return Ok(len);
        }
    }
}

#[tokio::test]
async fn a_count_is_the_length_of_its_list() -> anyhow::Result<()> {
    let (_store_dir, schema) = schema().await?;

    for (count_field, list_field, row_field) in QUERIES {
        // `[all, canonical, not canonical]`
        let mut counts = [0; 3];
        for (counted, filter) in counts.iter_mut().zip(FILTERS) {
            *counted = count(&schema, count_field, filter).await?;
            let listed = list_len(&schema, list_field, row_field, filter).await?;

            assert_eq!(*counted, listed, "{count_field}({filter})");
        }

        // the count with no filter is read from a counter of the store, and
        // the other two are scans: they must add up to it
        let [all, canonical, not_canonical] = counts;
        assert!(all > 0, "{count_field}: the fixture has no rows");
        assert_eq!(all, canonical + not_canonical, "{count_field}");
    }

    // the fixture has blocks on the canonical chain and on forks
    let canonical = count(&schema, "blocksCount", "query: {canonical: true}").await?;
    let all = count(&schema, "blocksCount", "").await?;
    assert!(0 < canonical && canonical < all, "{canonical} of {all} blocks");

    Ok(())
}

#[tokio::test]
async fn a_scan_past_the_time_limit_stops_with_an_error() -> anyhow::Result<()> {
    let (_store_dir, schema) = schema().await?;

    // a filter makes each query scan, and no scan fits a zero time limit
    let queries = QUERIES.iter().flat_map(|(count_field, list_field, row_field)| {
        [
            format!("{{ {count_field}(query: {{canonical: true}}) }}"),
            format!("{{ {list_field}(query: {{canonical: true}}) {{ {row_field} }} }}"),
        ]
    });

    for query in queries {
        let request = Request::new(&query).data(ScanTimeLimit(Duration::ZERO));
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
