//! The reference data in `tests/data/archive_compat`:
//! - two devnet blocks (595435 and 595437), made smaller: no SNARK work, and
//!   short placeholders for the proofs and the verification key data. All the
//!   commands and `accounts_accessed` are complete.
//! - `archive-answers.json`: the answers of the devnet archive-node-api for
//!   four accounts in these blocks, recorded on 2026-12-06 with all the fields
//!   of `events(input: {address, from, to})` and `actions(input: ...)`.

use super::*;
use crate::constants::MAINNET_TRANSITION_FRONTIER_K;
use serde_json::{json, Value};
use std::path::PathBuf;

const DIR: &str = "./tests/data/archive_compat";
const BLOCKS: [&str; 2] = [
    "devnet-595435-3NKNLjvNM21jutS93Mfvj2zwd9Ddwkap13GBSySxaaJuWZVyRwqz.json",
    "devnet-595437-3NLeyjKZfWVDmpYRASxpVnwyCw1r2CQkAwZ9KQHw79vurRqsPafs.json",
];

/// Emits one action in 595435 and one action and one event in 595437
const ACCOUNT: &str = "B62qmd5mf69b8ZJQi4Lss7onYY5rLbeDio5qdMCGHhqxRSoRkNAUvqc";

fn block(height: u64) -> Box<PrecomputedBlockV2> {
    let name = BLOCKS
        .iter()
        .find(|name| name.contains(&height.to_string()))
        .expect("block in the reference data");
    let path = PathBuf::from(DIR).join(name);

    match PrecomputedBlock::from_path(&path).expect("block parses") {
        PrecomputedBlock::V2(block) => block,
        PrecomputedBlock::V1(_) => panic!("v2 block expected"),
    }
}

/// `{ <public key>: { "events": [...], "actions": [...] } }`
fn archive_answers() -> serde_json::Map<String, Value> {
    let contents = std::fs::read(PathBuf::from(DIR).join("archive-answers.json")).unwrap();
    serde_json::from_slice(&contents).unwrap()
}

/// The chain heights that the archive had when it gave the answer
fn heights(block_info: &Value) -> ChainHeights {
    let pending = (block_info["height"].as_u64().unwrap()
        + block_info["distanceFromMaxBlockHeight"].as_u64().unwrap()) as u32;

    ChainHeights {
        canonical: pending - MAINNET_TRANSITION_FRONTIER_K,
        pending,
    }
}

/// Compares one row of an answer with the archive. The account update ids are
/// archive row ids, so only their relations are compared
fn assert_same_data(data: &[EmittedData], archive: &Value, context: &str) {
    let archive = archive.as_array().unwrap();
    assert_eq!(data.len(), archive.len(), "{context}: number of entries");

    for (entry, archive) in data.iter().zip(archive) {
        let info = &entry.transaction_info;
        let archive_info = &archive["transactionInfo"];

        assert_eq!(json!(entry.data), archive["data"], "{context}: data");
        assert_eq!(
            json!({
                "status": info.status,
                "hash": info.hash,
                "memo": info.memo,
                "authorizationKind": info.authorization_kind,
                "sequenceNumber": info.sequence_number,
            }),
            json!({
                "status": archive_info["status"],
                "hash": archive_info["hash"],
                "memo": archive_info["memo"],
                "authorizationKind": archive_info["authorizationKind"],
                "sequenceNumber": archive_info["sequenceNumber"],
            }),
            "{context}: transactionInfo"
        );

        // same number of account updates, and the same position of this one
        let ids = &info.zkapp_account_update_ids;
        let archive_ids = archive_info["zkappAccountUpdateIds"].as_array().unwrap();
        let position = |ids: Vec<String>, id: &str| ids.iter().position(|i| i == id);

        assert_eq!(ids.len(), archive_ids.len(), "{context}: update ids");
        assert_eq!(
            position(
                ids.iter().map(|id| id.unwrap().to_string()).collect(),
                &entry.account_update_id
            ),
            position(
                archive_ids.iter().map(|id| id.to_string()).collect(),
                archive["accountUpdateId"].as_str().unwrap()
            ),
            "{context}: position of the account update"
        );
    }
}

fn assert_same_block_info(block: &PrecomputedBlockV2, archive: &Value, context: &str) {
    let info = block_info(block, heights(archive));
    assert_eq!(
        json!({
            "height": info.height,
            "stateHash": info.state_hash,
            "parentHash": info.parent_hash,
            "ledgerHash": info.ledger_hash,
            "chainStatus": info.chain_status,
            "timestamp": info.timestamp,
            "globalSlotSinceHardfork": info.global_slot_since_hardfork,
            "globalSlotSinceGenesis": info.global_slot_since_genesis,
            "distanceFromMaxBlockHeight": info.distance_from_max_block_height,
        }),
        *archive,
        "{context}: blockInfo"
    );
}

#[test]
fn events_match_the_archive() -> anyhow::Result<()> {
    let token = TokenAddress::default();
    let mut rows = 0;

    for (address, answer) in archive_answers() {
        let pk = PublicKey::new(address.as_str())?;

        for row in answer["events"].as_array().unwrap() {
            let height = row["blockInfo"]["height"].as_u64().unwrap();
            let context = format!("events of {address} at {height}");
            let block = block(height);

            assert_same_block_info(&block, &row["blockInfo"], &context);
            assert_same_data(
                &emitted_data(&block, &pk, &token, Emitted::Events)?,
                &row["eventData"],
                &context,
            );
            rows += 1;
        }
    }

    assert_eq!(rows, 5);
    Ok(())
}

#[test]
fn actions_match_the_archive() -> anyhow::Result<()> {
    let token = TokenAddress::default();
    let mut rows = 0;

    for (address, answer) in archive_answers() {
        let pk = PublicKey::new(address.as_str())?;

        for row in answer["actions"].as_array().unwrap() {
            let height = row["blockInfo"]["height"].as_u64().unwrap();
            let context = format!("actions of {address} at {height}");
            let block = block(height);

            assert_same_block_info(&block, &row["blockInfo"], &context);
            assert_same_data(
                &emitted_data(&block, &pk, &token, Emitted::Actions)?,
                &row["actionData"],
                &context,
            );

            let [one, two, three, four, five] =
                action_states(&block, &pk, &token)?.expect("zkApp account");
            assert_eq!(
                json!({
                    "actionStateOne": one,
                    "actionStateTwo": two,
                    "actionStateThree": three,
                    "actionStateFour": four,
                    "actionStateFive": five,
                }),
                row["actionState"],
                "{context}: actionState"
            );
            assert_eq!(row["transactionInfo"], Value::Null);
            rows += 1;
        }
    }

    assert_eq!(rows, 6);
    Ok(())
}

#[test]
fn an_account_gets_only_its_own_data() -> anyhow::Result<()> {
    let token = TokenAddress::default();
    let block = block(595437);

    // an account update with no event and no action
    let pk = PublicKey::new("B62qrwsFnHzSS8nryP9YaGBXx237bsCEC2n4zUTyyF2yGuL6JX77YeM")?;
    assert!(emitted_data(&block, &pk, &token, Emitted::Events)?.is_empty());
    assert!(emitted_data(&block, &pk, &token, Emitted::Actions)?.is_empty());

    // the account on another token is another account
    let pk = PublicKey::new(ACCOUNT)?;
    let other = TokenAddress::new("xosVXFFDvDiKvHSDAaHvrTSRtoa5Graf2J7LM5Smb4GNTrT2Hn").unwrap();
    assert!(!emitted_data(&block, &pk, &token, Emitted::Events)?.is_empty());
    assert!(emitted_data(&block, &pk, &other, Emitted::Events)?.is_empty());
    assert_eq!(action_states(&block, &pk, &other)?, None);

    Ok(())
}

/// The search for `fromActionState` uses this relation
#[test]
fn second_action_state_is_the_state_before_the_block() -> anyhow::Result<()> {
    let token = TokenAddress::default();
    let pk = PublicKey::new(ACCOUNT)?;

    // the account has no action in 595436
    let first = action_states(&block(595435), &pk, &token)?.unwrap();
    let second = action_states(&block(595437), &pk, &token)?.unwrap();

    assert_ne!(first[0], second[0]);
    assert_eq!(second[1], first[0]);
    Ok(())
}

#[test]
fn sequence_numbers_count_the_internal_commands_of_the_first_part() {
    // each part: (user commands, internal commands)
    assert_eq!(first_sequence_numbers([(4, 1), (3, 2)].into_iter()), [0, 5]);
    assert_eq!(first_sequence_numbers([(4, 3)].into_iter()), [0]);
    assert_eq!(first_sequence_numbers([(0, 2), (2, 1)].into_iter()), [0, 2]);
    assert!(first_sequence_numbers([].into_iter()).is_empty());

    // 595435: 4 user commands and 1 internal command, then 3 user commands.
    // The archive gives 5 and 6 for the first two commands of the second part
    let block = block(595435);
    let numbers: Vec<u32> = commands_with_sequence_number(&block.staged_ledger_diff)
        .into_iter()
        .map(|(number, _)| number)
        .collect();
    assert_eq!(numbers, [0, 1, 2, 3, 5, 6, 7]);
}

#[test]
fn field_elements_are_decimal() -> anyhow::Result<()> {
    assert_eq!(field_to_decimal(&format!("0x{:064X}", 1))?, "1");
    assert_eq!(field_to_decimal("0x00ff")?, "255");
    assert_eq!(field_to_decimal("0042")?, "42");
    // the empty action state
    assert_eq!(
        field_to_decimal("0x3772BC5435B957F81F86F752E93F2E29E886AC24580B3D1EC879C1DAD26965F9")?,
        "25079927036070901246064867767436987657692091363973573142121686150614948079097"
    );
    assert!(field_to_decimal("0xZZ").is_err());
    assert!(field_to_decimal("B62q").is_err());
    Ok(())
}

#[test]
fn window_rules() {
    let window = |from, to| Window::new(from, to, 600_000);

    // no range: the last blocks, with the best tip
    assert_eq!(
        window(None, None),
        Ok(Window {
            from: 590_000,
            to: 600_001
        })
    );
    assert_eq!(
        Window::new(None, None, 100),
        Ok(Window { from: 0, to: 101 })
    );

    // `from` only, `to` only
    assert_eq!(
        window(Some(1000), None),
        Ok(Window {
            from: 1000,
            to: 11_000
        })
    );
    assert_eq!(
        window(None, Some(595_000)),
        Ok(Window {
            from: 585_000,
            to: 595_000
        })
    );
    assert_eq!(window(None, Some(500)), Ok(Window { from: 0, to: 500 }));

    // the two limits
    assert_eq!(
        window(Some(1000), Some(2000)),
        Ok(Window {
            from: 1000,
            to: 2000
        })
    );
    assert_eq!(
        window(Some(1000), Some(11_000)),
        Ok(Window {
            from: 1000,
            to: 11_000
        })
    );
    assert_eq!(
        window(Some(2000), Some(1000)),
        Err("to must be greater than from".to_string())
    );
    assert_eq!(
        window(Some(1000), Some(11_001)),
        Err("The block range is too large. The maximum range is 10000".to_string())
    );

    // 0 is the same as no limit
    assert_eq!(window(Some(0), Some(0)), window(None, None));
    assert_eq!(window(Some(0), Some(595_000)), window(None, Some(595_000)));
}

#[test]
fn chain_status_and_distance() {
    let block = block(595435);
    let info = |pending: u32| {
        let canonical = pending.saturating_sub(MAINNET_TRANSITION_FRONTIER_K);
        let info = block_info(&block, ChainHeights { canonical, pending });
        (info.chain_status, info.distance_from_max_block_height)
    };

    assert_eq!(info(595_435), ("pending".to_string(), 0));
    assert_eq!(info(595_724), ("pending".to_string(), 289));
    assert_eq!(info(595_725), ("canonical".to_string(), 290));
}

fn hash(n: u32) -> StateHash {
    StateHash(format!("block-{n}"))
}

/// One row for each field element, highest block first
fn rows(heights: &[u32]) -> impl Iterator<Item = anyhow::Result<(u32, StateHash)>> + '_ {
    heights.iter().map(|height| Ok((*height, hash(*height))))
}

#[test]
fn account_blocks_are_split_by_the_window() -> anyhow::Result<()> {
    let window = Window { from: 10, to: 20 };
    let heights = [25, 25, 20, 19, 19, 19, 12, 10, 9, 9, 7, 3];
    let entry = |height: u32| (height, hash(height));

    // events: nothing below the window is necessary
    let blocks = account_blocks(rows(&heights), window, 0)?;
    assert_eq!(blocks.above, [entry(20), entry(25)]);
    assert_eq!(blocks.window, [entry(10), entry(12), entry(19)]);
    assert!(blocks.below.is_empty());
    assert!(!blocks.truncated);

    // the search for an action state reads the blocks below the window
    let blocks = account_blocks(rows(&heights), window, 2)?;
    assert_eq!(blocks.below, [entry(9), entry(7)]);
    assert!(blocks.truncated);

    let blocks = account_blocks(rows(&heights), window, 3)?;
    assert_eq!(blocks.below, [entry(9), entry(7), entry(3)]);
    assert!(!blocks.truncated);

    Ok(())
}

/// Action states after the blocks 3, 7, 12, 19 and 25 of an account whose
/// state before its first action is 0: after block `n` the first state is
/// `100 * n`, and the second state is the state before the block
fn states_after(height: u32) -> [String; 5] {
    let chain = [(3, 0), (7, 3), (12, 7), (19, 12), (25, 19)];
    let (_, before) = chain.iter().find(|(h, _)| *h == height).unwrap();
    let field = |n: u32| (n * 100).to_string();

    [field(height), field(*before), field(1), field(1), field(1)]
}

/// Searches with the window 10..20 (blocks 12 and 19), block 25 above it, and
/// the blocks 7 and 3 below it
fn resolve(argument: BoundaryArgument, value: &str) -> Result<Boundary, String> {
    let window = Window { from: 10, to: 20 };
    let blocks = account_blocks(rows(&[25, 19, 12, 7, 3]), window, 10).unwrap();
    let window_states: Vec<_> = blocks
        .window
        .iter()
        .map(|(height, _)| (*height, states_after(*height)))
        .collect();
    let mut search = BoundarySearch {
        address: "B62qaccount",
        window,
        window_states: &window_states,
        blocks: &blocks,
        ledger_state: None,
        load: |state_hash: &StateHash| -> anyhow::Result<[String; 5]> {
            let height = state_hash.0.trim_start_matches("block-").parse()?;
            Ok(states_after(height))
        },
    };

    search.resolve(argument, value).map_err(|e| e.message)
}

#[test]
fn action_state_in_the_window() {
    use BoundaryArgument::*;

    assert_eq!(resolve(From, "1200"), Ok(Boundary::At(12)));
    assert_eq!(resolve(End, "1900"), Ok(Boundary::At(19)));
    // a hexadecimal value is the same value
    assert_eq!(resolve(From, "0x4B0"), Ok(Boundary::At(12)));

    // inclusive on the two sides
    assert!(keeps(From, Some(Boundary::At(12)), 12));
    assert!(!keeps(From, Some(Boundary::At(19)), 12));
    assert!(keeps(End, Some(Boundary::At(12)), 12));
    assert!(!keeps(End, Some(Boundary::At(12)), 19));
    assert!(keeps(From, None, 12) && keeps(End, None, 12));
}

#[test]
fn action_state_out_of_the_window() {
    use BoundaryArgument::*;

    // the state when the window began: `from` loses nothing, `end` is below
    assert_eq!(resolve(From, "700"), Ok(Boundary::BeforeWindow));
    assert!(keeps(From, Some(Boundary::BeforeWindow), 12));
    assert!(!keeps(End, Some(Boundary::BeforeWindow), 12));
    assert_eq!(
        resolve(End, "700"),
        Err(
            "endActionState 700 is at block height 7, which is below the queried block range \
             starting at 10, and this account emitted actions in between. The answer would be \
             missing them. Retry with from: 7 (at most 10000 blocks per query, so paginate if \
             needed)."
                .to_string()
        )
    );

    // above the window: `from` keeps nothing, `end` keeps all
    assert_eq!(resolve(From, "2500"), Ok(Boundary::At(25)));
    assert!(!keeps(From, Some(Boundary::At(25)), 19));
    assert!(keeps(End, Some(Boundary::At(25)), 19));

    // below the window, with actions between: the answer is not complete
    for argument in [From, End] {
        let error = resolve(argument, "300").unwrap_err();
        assert!(
            error.contains("is at block height 3, which is below"),
            "{error}"
        );
        assert!(error.contains("Retry with from: 3 "), "{error}");
    }

    // the state before the first action of the account
    let error = resolve(From, "0").unwrap_err();
    assert!(
        error.contains("fromActionState 0 is below the queried block range"),
        "{error}"
    );

    // not a state of the account
    assert_eq!(
        resolve(From, "4242"),
        Err("fromActionState 4242 is not an action state of account B62qaccount".to_string())
    );
    assert_eq!(
        resolve(End, "not a field"),
        Err("endActionState not a field is not an action state of account B62qaccount".to_string())
    );
}

const EVENTS_QUERY: &str =
    "{ events(input: {address: \"B62qmd5mf69b8ZJQi4Lss7onYY5rLbeDio5qdMCGHhqxRSoRkNAUvqc\"}) \
     { __typename blockInfo { __typename height stateHash parentHash ledgerHash chainStatus \
     timestamp globalSlotSinceHardfork globalSlotSinceGenesis distanceFromMaxBlockHeight } \
     eventData { __typename accountUpdateId data transactionInfo { __typename status hash memo \
     authorizationKind sequenceNumber zkappAccountUpdateIds } } } }";

const ACTIONS_QUERY: &str =
    "{ actions(input: {address: \"B62qmd5mf69b8ZJQi4Lss7onYY5rLbeDio5qdMCGHhqxRSoRkNAUvqc\", \
     tokenId: \"wSHV2S4qX9jFsLjQo8r1BsMLH2ZRKsZx6EJd1sbozGPieEC4Jf\", status: ALL, from: 1, to: \
     100}) { __typename blockInfo { height stateHash parentHash ledgerHash chainStatus timestamp \
     globalSlotSinceHardfork globalSlotSinceGenesis distanceFromMaxBlockHeight } \
     transactionInfo { hash } actionState { __typename actionStateOne actionStateTwo \
     actionStateThree actionStateFour actionStateFive } actionData { __typename accountUpdateId \
     data transactionInfo { status hash memo authorizationKind sequenceNumber \
     zkappAccountUpdateIds } } } }";

/// Runs the queries through the full GraphQL schema on an empty store. The
/// query text of an archive-node-api client must be valid, and the queries
/// with the `query` argument must not break
#[tokio::test]
async fn queries_have_the_expected_shape() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = std::sync::Arc::new(IndexerStore::new(dir.path(), true).unwrap());
    let schema = crate::web::graphql::build_schema(store, 0, 0, 0, false);
    let run = |query: &'static str| {
        let schema = schema.clone();
        async move {
            let response = schema.execute(query).await;
            let errors: Vec<String> = response.errors.into_iter().map(|e| e.message).collect();
            (response.data.into_json().unwrap(), errors)
        }
    };

    // the archive-node-api form
    assert_eq!(run(EVENTS_QUERY).await, (json!({ "events": [] }), vec![]));
    assert_eq!(run(ACTIONS_QUERY).await, (json!({ "actions": [] }), vec![]));

    // the indexer form
    let events = "{ events(query: {publicKey: \"B62qmd5mf69b8ZJQi4Lss7onYY5rLbeDio5qdMCGHhqxRSoRkNAUvqc\"}, \
                  sortBy: BLOCK_HEIGHT_DESC, limit: 5) { event txn { status txnHash memo } \
                  block { height globalSlot stateHash canonicity } } }";
    let actions = "{ actions(query: {publicKey: \"B62qmd5mf69b8ZJQi4Lss7onYY5rLbeDio5qdMCGHhqxRSoRkNAUvqc\"}) \
                   { action txn { status txnHash memo } block { height } } }";
    assert_eq!(run(events).await, (json!({ "events": [] }), vec![]));
    assert_eq!(run(actions).await, (json!({ "actions": [] }), vec![]));

    // exactly one of the two arguments
    for query in [
        "{ events { event } }",
        "{ actions { action } }",
        "{ events(input: {address: \"B62q\"}, query: {publicKey: \"B62q\"}) { event } }",
        "{ actions(input: {address: \"B62q\"}, query: {publicKey: \"B62q\"}) { action } }",
    ] {
        let (_, errors) = run(query).await;
        assert_eq!(errors, [ONE_ARGUMENT], "{query}");
    }

    // errors of the archive-node-api form
    let (_, errors) = run("{ events(input: {address: \"B62qmd5mf69b8ZJQi4Lss7onYY5rLbeDio5qdMCGHhqxRSoRkNAUvqc\", from: 20, to: 10}) { blockInfo { height } } }").await;
    assert_eq!(errors, ["to must be greater than from"]);
    let (_, errors) =
        run("{ actions(input: {address: \"not a key\"}) { blockInfo { height } } }").await;
    assert_eq!(errors, ["Invalid public key: not a key"]);
}
