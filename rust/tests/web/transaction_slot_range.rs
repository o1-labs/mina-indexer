//! `transactions` takes global slot and date bounds. Every sort order must
//! answer them with exactly the transactions of the blocks in the bounds, a
//! block's date being the start of its slot.

use super::counts::{data, schema, IndexerSchema};
use async_graphql::{Request, Variables};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const LIST: &str = "query ($query: TransactionQueryInput, $sortBy: TransactionSortByInput) {
    transactions(query: $query, sortBy: $sortBy, limit: 1000) {
        hash globalSlot block { dateTime }
    }
}";

const SORTS: [&str; 4] = [
    "BLOCKHEIGHT_ASC",
    "BLOCKHEIGHT_DESC",
    "GLOBALSLOT_ASC",
    "GLOBALSLOT_DESC",
];

async fn list(schema: &IndexerSchema, filter: &Value, sort_by: &str) -> anyhow::Result<Vec<Value>> {
    let variables = Variables::from_json(json!({ "query": filter, "sortBy": sort_by }));
    let data = data(schema, Request::new(LIST).variables(variables)).await?;
    Ok(data["transactions"].as_array().unwrap().clone())
}

fn hashes<'a>(rows: impl IntoIterator<Item = &'a Value>) -> BTreeSet<String> {
    rows.into_iter()
        .map(|row| row["hash"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn slot_and_date_bounds_find_the_transactions_of_their_blocks() -> anyhow::Result<()> {
    let (_store_dir, schema) = schema().await?;
    let all = list(&schema, &Value::Null, "GLOBALSLOT_ASC").await?;
    let slot = |row: &Value| row["globalSlot"].as_u64().unwrap();
    assert!(all.len() > 1, "{} transactions", all.len());

    // the first, a middle and the last slot with transactions
    let slots: BTreeSet<u64> = all.iter().map(slot).collect();
    let slots: Vec<u64> = slots.into_iter().collect();
    let (first, last) = (slots[0], slots[slots.len() - 1]);

    for at in [first, slots[slots.len() / 2], last] {
        let in_slot: Vec<&Value> = all.iter().filter(|row| slot(row) == at).collect();
        let expected = hashes(in_slot.iter().copied());
        let date = &in_slot[0]["block"]["dateTime"];

        let filters = [
            json!({ "globalSlot_gte": at, "globalSlot_lte": at }),
            json!({ "globalSlot_gt": at - 1, "globalSlot_lt": at + 1 }),
            // a block's date is the start of its slot
            json!({ "dateTimeGte": date, "dateTimeLte": date }),
        ];
        for filter in filters {
            for sort_by in SORTS {
                let rows = list(&schema, &filter, sort_by).await?;
                assert_eq!(hashes(&rows), expected, "slot {at}, {filter}, {sort_by}");
            }
        }

        // bounds that hold no block answer with no transaction
        for filter in [
            json!({ "globalSlot_gt": at, "globalSlot_lt": at + 1 }),
            json!({ "dateTimeGt": date, "dateTimeLt": date }),
        ] {
            for sort_by in SORTS {
                let rows = list(&schema, &filter, sort_by).await?;
                assert!(rows.is_empty(), "slot {at}, {filter}, {sort_by}: {rows:?}");
            }
        }
    }

    // the whole range, and past either end
    for (filter, expected) in [
        (
            json!({ "globalSlot_gte": first, "globalSlot_lte": last }),
            hashes(&all),
        ),
        (json!({ "globalSlot_gt": last }), BTreeSet::new()),
        (json!({ "globalSlot_lt": first }), BTreeSet::new()),
    ] {
        for sort_by in SORTS {
            let rows = list(&schema, &filter, sort_by).await?;
            assert_eq!(hashes(&rows), expected, "{filter}, {sort_by}");
        }
    }
    Ok(())
}
