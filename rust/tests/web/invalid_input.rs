//! A query argument that names a genesis state hash or a token address is
//! checked: a value that is not one is refused with an error, not used.

use super::counts::schema;
use async_graphql::Request;

#[tokio::test]
async fn invalid_hashes_and_token_addresses_are_refused() -> anyhow::Result<()> {
    let (_dir, schema) = schema().await?;

    for (query, error) in [
        (
            r#"{ block(query: { genesisStateHash: "x" }) { stateHash } }"#,
            "Invalid genesis state hash",
        ),
        (
            r#"{ blocks(query: { genesisStateHash: "" }) { stateHash } }"#,
            "Invalid genesis state hash",
        ),
        (
            r#"{ blocksCount(query: { genesisStateHash: "3N" }) }"#,
            "Invalid genesis state hash",
        ),
        (
            r#"{ accounts(query: { token: "x" }) { publicKey } }"#,
            "Invalid token address",
        ),
        (
            r#"{ stagedLedgerAccounts(query: { token: "x" }) { publicKey } }"#,
            "Invalid token address",
        ),
    ] {
        let response = schema.execute(Request::new(query)).await;
        assert!(
            response.errors.iter().any(|e| e.message.contains(error)),
            "{query}: {:?}",
            response.errors
        );
    }
    Ok(())
}

#[tokio::test]
async fn transactions_at_a_height_without_a_block_sorted_by_slot() -> anyhow::Result<()> {
    let (_dir, schema) = schema().await?;

    let best = schema
        .execute(Request::new(
            "{ blocks(sortBy: BLOCKHEIGHT_DESC, limit: 1) { blockHeight } }",
        ))
        .await
        .data
        .into_json()?["blocks"][0]["blockHeight"]
        .as_u64()
        .expect("a best block");

    // the best block has no block above it, a height past it has none at all
    for height in [best, best + 1_000_000] {
        for sort_by in ["GLOBALSLOT_ASC", "DATETIME_DESC"] {
            let query = format!(
                "{{ transactions(query: {{ blockHeight: {height} }}, sortBy: {sort_by}) {{ hash }} }}"
            );
            let response = schema.execute(Request::new(query.clone())).await;
            assert!(response.errors.is_empty(), "{query}: {:?}", response.errors);
        }
    }
    Ok(())
}
