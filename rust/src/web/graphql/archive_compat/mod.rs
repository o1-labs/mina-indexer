//! Archive-node-api compatible answers for the `events` and `actions` queries
//!
//! The archive-node-api answers `events(input: ...)` and `actions(input:
//! ...)` with one row for each block. A row holds the block
//! (`blockInfo`) and one entry for each event or action that the account
//! emitted in that block. This module gives the same answer from the blocks
//! in the store. The store format does not change.
//!
//! How an answer is made:
//! 1. The event (or action) store of the account gives the blocks that hold
//!    events (or actions) of the account. This store holds best-chain data
//!    only: final blocks and pending blocks of the best chain.
//! 2. Each of these blocks is read from the block store. [`emitted_data`] gives
//!    the entries, and [`action_states`] gives the account's action state after
//!    the block.
//!
//! # Account update ids
//!
//! `accountUpdateId` and `zkappAccountUpdateIds` are row ids of the archive
//! database. No other service can calculate them. The values here are
//! synthetic: `sequenceNumber * 4096 + index`, where `index` is the position
//! of the account update in its command (depth-first order). They are unique
//! in one block. They are not unique between blocks, and they are not equal
//! to the archive values. The relations are the same as in the archive:
//! `accountUpdateId` is the element of its command's `zkappAccountUpdateIds`
//! at the position of the account update.

use super::network_state;
use crate::{
    base::{public_key::PublicKey, state_hash::StateHash},
    block::{
        precomputed::{v2::PrecomputedBlockV2, PrecomputedBlock},
        store::BlockStore,
    },
    command::{CommandStatusData, UserCommandWithStatus, UserCommandWithStatusT},
    constants::GRAPHQL_MAX_PAGE_SIZE,
    ledger::{store::best::BestLedgerStore, token::TokenAddress},
    mina_blocks::v2::{
        staged_ledger_diff::{
            AccountUpdate, AccountUpdates, Authorization, Elt, ProofOrSignature, StagedLedgerDiff,
            UserCommand, UserCommandData,
        },
        zkapp::{action_state::ActionStateWithMeta, event::ZkappEventWithMeta},
    },
    store::{
        zkapp::{actions::ZkappActionStore, events::ZkappEventStore},
        IndexerStore,
    },
};
use anyhow::{anyhow, bail, Context};
use async_graphql::{Enum, InputObject, SimpleObject};
use speedb::Direction;

/// Largest block range of one query, as in the archive-node-api
pub const BLOCK_RANGE_SIZE: u32 = 10_000;

/// Most blocks that one query reads from the block store
pub const MAX_BLOCKS_PER_QUERY: usize = GRAPHQL_MAX_PAGE_SIZE;

/// Synthetic account update id: `sequence number * UPDATE_ID_RADIX + index`
const UPDATE_ID_RADIX: u32 = 4096;

/// Error text when `input` and `query` are both given, or both absent
pub const ONE_ARGUMENT: &str = "Give exactly one of the arguments `input` (archive-node-api \
                                compatible) and `query`";

/// Filter for the consensus status of the block
#[derive(Default, Enum, Copy, Clone, Debug, Eq, PartialEq)]
pub enum BlockStatusFilter {
    /// All blocks
    #[default]
    All,

    /// Only pending blocks
    Pending,

    /// Only canonical (finalized) blocks
    Canonical,
}

/// Filter events from a specific account (archive-node-api compatible)
///
/// The server limits the block range to 10,000 blocks. With no `from` and
/// no `to`, the answer covers the last 10,000 blocks.
#[derive(InputObject, Debug)]
pub struct EventFilterOptionsInput {
    pub address: String,

    pub token_id: Option<String>,

    pub status: Option<BlockStatusFilter>,

    /// Mina block height to filter events to, exclusive
    pub to: Option<u32>,

    /// Mina block height to filter events from, inclusive
    pub from: Option<u32>,
}

/// Filter actions from a specific account (archive-node-api compatible)
///
/// The server limits the block range to 10,000 blocks. With no `from` and
/// no `to`, the answer covers the last 10,000 blocks.
#[derive(InputObject, Debug)]
pub struct ActionFilterOptionsInput {
    pub address: String,

    pub token_id: Option<String>,

    pub status: Option<BlockStatusFilter>,

    /// Mina block height to filter actions to, exclusive
    pub to: Option<u32>,

    /// Mina block height to filter actions from, inclusive
    pub from: Option<u32>,

    /// Filter for actions that happened after this action state, inclusive
    pub from_action_state: Option<String>,

    /// Filter for actions that happened before this action state, inclusive
    pub end_action_state: Option<String>,
}

/// Block of an archive-node-api compatible `events` or `actions` answer. The
/// archive-node-api names this type `BlockInfo`
#[derive(SimpleObject, Debug, Clone, PartialEq, Eq)]
pub struct ArchiveBlockInfo {
    pub height: u32,

    pub state_hash: String,

    pub parent_hash: String,

    /// Staged ledger hash of the block
    pub ledger_hash: String,

    /// `canonical` (final: k blocks or more below the best tip) or `pending`
    pub chain_status: String,

    /// Block time in milliseconds since the Unix epoch
    pub timestamp: String,

    pub global_slot_since_hardfork: u32,

    pub global_slot_since_genesis: u32,

    /// Best tip height minus the height of this block
    pub distance_from_max_block_height: u32,
}

/// zkApp command of an event or an action
#[derive(SimpleObject, Debug, Clone, PartialEq, Eq)]
pub struct TransactionInfo {
    pub status: String,

    pub hash: String,

    /// Base58check memo
    pub memo: String,

    /// Authorization kind of the account update: `Proof`, `Signature` or
    /// `None_given`
    pub authorization_kind: String,

    /// Position of the command in the transactions of the block
    pub sequence_number: u32,

    /// Synthetic ids of the account updates of the command, in depth-first
    /// order. Unique in one block. Not the row ids of an archive database
    pub zkapp_account_update_ids: Vec<Option<u32>>,
}

/// One event of an account update
#[derive(SimpleObject, Debug, Clone, PartialEq, Eq)]
pub struct EventData {
    /// Synthetic id of the account update. Unique in one block. Not the row
    /// id of an archive database
    pub account_update_id: String,

    pub transaction_info: Option<TransactionInfo>,

    /// Field elements of the event, as decimal text
    pub data: Vec<Option<String>>,
}

/// One action of an account update
#[derive(SimpleObject, Debug, Clone, PartialEq, Eq)]
pub struct ActionData {
    /// Synthetic id of the account update. Unique in one block. Not the row
    /// id of an archive database
    pub account_update_id: String,

    pub transaction_info: Option<TransactionInfo>,

    /// Field elements of the action, as decimal text
    pub data: Vec<Option<String>>,
}

/// The five action states of the account after the block, as decimal text
#[derive(SimpleObject, Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionStates {
    pub action_state_one: Option<String>,

    pub action_state_two: Option<String>,

    pub action_state_three: Option<String>,

    pub action_state_four: Option<String>,

    pub action_state_five: Option<String>,
}

/// What an account update emits
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Emitted {
    Events,
    Actions,
}

/// One event or one action, with its account update and its command
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmittedData {
    pub account_update_id: String,
    pub transaction_info: TransactionInfo,
    pub data: Vec<String>,
}

/// Events of the account in one block
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventsOfBlock {
    pub block_info: ArchiveBlockInfo,
    pub data: Vec<EmittedData>,
}

/// Actions of the account in one block, and its action state after the block
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionsOfBlock {
    pub block_info: ArchiveBlockInfo,
    pub data: Vec<EmittedData>,
    pub action_states: [String; 5],
}

/// Final height and best tip height
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainHeights {
    /// Highest final block (k blocks below the best tip)
    pub canonical: u32,

    /// Best tip
    pub pending: u32,
}

/// Block heights of one query: `from` is inclusive, `to` is exclusive
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub from: u32,
    pub to: u32,
}

/// Blocks that hold events (or actions) of one account, split by the window
#[derive(Debug, Default, PartialEq, Eq)]
struct AccountBlocks {
    /// At or above `to`, lowest first
    above: Vec<(u32, StateHash)>,

    /// In the window, lowest first
    window: Vec<(u32, StateHash)>,

    /// Below `from`, highest first
    below: Vec<(u32, StateHash)>,

    /// `above` or `below` does not hold all the blocks
    truncated: bool,
}

/// Position of an action state compared with the blocks of the window
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Boundary {
    /// The account got this action state in the block at this height
    At(u32),

    /// The account had this action state when the window began
    BeforeWindow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BoundaryArgument {
    From,
    End,
}

/// Data for the search of an action state. `load` gives the five action
/// states of the account after a block
struct BoundarySearch<'a, L> {
    address: &'a str,
    window: Window,
    window_states: &'a [(u32, [String; 5])],
    blocks: &'a AccountBlocks,
    ledger_state: Option<String>,
    load: L,
}

/// Account, window and chain heights of one query
struct Request {
    pk: PublicKey,
    token: TokenAddress,
    status: BlockStatusFilter,
    window: Window,
    heights: ChainHeights,
}

///////////////////////////
// answers from the store //
///////////////////////////

/// Archive-node-api compatible `events` answer: one element for each block,
/// lowest block first
pub fn events(
    db: &IndexerStore,
    input: &EventFilterOptionsInput,
) -> async_graphql::Result<Vec<EventsOfBlock>> {
    let request = Request::new(
        db,
        &input.address,
        input.token_id.as_deref(),
        input.status,
        (input.from, input.to),
    )?;
    let rows = db
        .events_iterator(&request.pk, &request.token, None, Direction::Reverse)
        .flatten()
        .map(|(_, value)| -> anyhow::Result<(u32, StateHash)> {
            let event: ZkappEventWithMeta = serde_json::from_slice(&value)?;
            Ok((event.block_height, event.state_hash))
        });
    let blocks = account_blocks(rows, request.window, 0)?;
    let selected: Vec<_> = blocks
        .window
        .iter()
        .filter(|(height, _)| request.matches_status(*height))
        .collect();
    check_block_limit(selected.len(), "events")?;

    let mut events = Vec::with_capacity(selected.len());
    for (_, state_hash) in selected {
        let block = load_block(db, state_hash)?;
        let data = emitted_data(&block, &request.pk, &request.token, Emitted::Events)?;

        if !data.is_empty() {
            events.push(EventsOfBlock {
                block_info: block_info(&block, request.heights),
                data,
            });
        }
    }

    Ok(events)
}

/// Archive-node-api compatible `actions` answer: one element for each block,
/// lowest block first
pub fn actions(
    db: &IndexerStore,
    input: &ActionFilterOptionsInput,
) -> async_graphql::Result<Vec<ActionsOfBlock>> {
    let request = Request::new(
        db,
        &input.address,
        input.token_id.as_deref(),
        input.status,
        (input.from, input.to),
    )?;
    let has_boundary = input.from_action_state.is_some() || input.end_action_state.is_some();
    let rows = db
        .actions_iterator(&request.pk, &request.token, None, Direction::Reverse)
        .flatten()
        .map(|(_, value)| -> anyhow::Result<(u32, StateHash)> {
            let action: ActionStateWithMeta = serde_json::from_slice(&value)?;
            Ok((action.block_height, action.state_hash))
        });
    let below_limit = if has_boundary {
        MAX_BLOCKS_PER_QUERY
    } else {
        0
    };
    let blocks = account_blocks(rows, request.window, below_limit)?;
    check_block_limit(blocks.window.len(), "actions")?;

    let mut actions = Vec::with_capacity(blocks.window.len());
    for (_, state_hash) in &blocks.window {
        let block = load_block(db, state_hash)?;
        let data = emitted_data(&block, &request.pk, &request.token, Emitted::Actions)?;
        let states = action_states(&block, &request.pk, &request.token)?;

        // no state: the account is not a zkApp account after this block
        if let (false, Some(action_states)) = (data.is_empty(), states) {
            actions.push(ActionsOfBlock {
                block_info: block_info(&block, request.heights),
                data,
                action_states,
            });
        }
    }

    if has_boundary {
        let (from, end) = action_state_boundaries(db, input, &request, &actions, &blocks)?;
        actions.retain(|block| keeps(BoundaryArgument::From, from, block.block_info.height));
        actions.retain(|block| keeps(BoundaryArgument::End, end, block.block_info.height));
    }
    actions.retain(|block| request.matches_status(block.block_info.height));

    Ok(actions)
}

/// Positions of `fromActionState` and `endActionState`
fn action_state_boundaries(
    db: &IndexerStore,
    input: &ActionFilterOptionsInput,
    request: &Request,
    actions: &[ActionsOfBlock],
    blocks: &AccountBlocks,
) -> async_graphql::Result<(Option<Boundary>, Option<Boundary>)> {
    let window_states: Vec<_> = actions
        .iter()
        .map(|block| (block.block_info.height, block.action_states.clone()))
        .collect();
    let ledger_state = match db.get_best_account(&request.pk, &request.token)? {
        Some(account) => match account.zkapp {
            Some(zkapp) => Some(field_to_decimal(&zkapp.action_state[0].0)?),
            None => None,
        },
        None => None,
    };
    let mut search = BoundarySearch {
        address: &input.address,
        window: request.window,
        window_states: &window_states,
        blocks,
        ledger_state,
        load: |state_hash: &StateHash| -> anyhow::Result<[String; 5]> {
            let block = load_block(db, state_hash)?;
            action_states(&block, &request.pk, &request.token)?
                .with_context(|| format!("no zkApp account in block {state_hash}"))
        },
    };
    let from = match &input.from_action_state {
        Some(value) => Some(search.resolve(BoundaryArgument::From, value)?),
        None => None,
    };
    let end = match &input.end_action_state {
        Some(value) => Some(search.resolve(BoundaryArgument::End, value)?),
        None => None,
    };

    Ok((from, end))
}

impl Request {
    fn new(
        db: &IndexerStore,
        address: &str,
        token_id: Option<&str>,
        status: Option<BlockStatusFilter>,
        (from, to): (Option<u32>, Option<u32>),
    ) -> async_graphql::Result<Self> {
        let pk = PublicKey::new(address)
            .map_err(|_| async_graphql::Error::new(format!("Invalid public key: {address}")))?;
        let token = match token_id {
            Some(token) => TokenAddress::new(token)
                .ok_or_else(|| async_graphql::Error::new(format!("Invalid token: {token}")))?,
            None => TokenAddress::default(),
        };
        let (canonical, pending) = network_state::max_block_heights(db)?;

        Ok(Self {
            pk,
            token,
            status: status.unwrap_or_default(),
            window: Window::new(from, to, pending).map_err(async_graphql::Error::new)?,
            heights: ChainHeights { canonical, pending },
        })
    }

    fn matches_status(&self, height: u32) -> bool {
        match self.status {
            BlockStatusFilter::All => true,
            BlockStatusFilter::Canonical => self.heights.is_canonical(height),
            BlockStatusFilter::Pending => !self.heights.is_canonical(height),
        }
    }
}

fn check_block_limit(blocks: usize, what: &str) -> async_graphql::Result<()> {
    if blocks > MAX_BLOCKS_PER_QUERY {
        return Err(async_graphql::Error::new(format!(
            "The block range holds {blocks} blocks with {what} of this account. The maximum is \
             {MAX_BLOCKS_PER_QUERY}. Use a smaller block range (from, to)"
        )));
    }
    Ok(())
}

fn load_block(
    db: &IndexerStore,
    state_hash: &StateHash,
) -> anyhow::Result<Box<PrecomputedBlockV2>> {
    match db.get_block(state_hash)? {
        Some((PrecomputedBlock::V2(block), _)) => Ok(block),
        Some(_) => bail!("block {state_hash} is not a v2 block"),
        None => bail!("no block {state_hash}"),
    }
}

/// Splits the blocks of an account by the window. `rows` gives the height and
/// the state hash of each stored event (or action), highest block first.
/// The scan stops below the window after `below_limit` blocks
fn account_blocks(
    rows: impl Iterator<Item = anyhow::Result<(u32, StateHash)>>,
    window: Window,
    below_limit: usize,
) -> anyhow::Result<AccountBlocks> {
    let mut blocks = AccountBlocks::default();
    let mut last: Option<StateHash> = None;

    for row in rows {
        let (height, state_hash) = row?;

        // one block gives one row for each field element
        if last.as_ref() == Some(&state_hash) {
            continue;
        }
        last = Some(state_hash.clone());

        if height >= window.to {
            if blocks.above.len() < MAX_BLOCKS_PER_QUERY {
                blocks.above.push((height, state_hash));
            } else {
                blocks.truncated = true;
            }
        } else if height >= window.from {
            blocks.window.push((height, state_hash));
        } else if blocks.below.len() < below_limit {
            blocks.below.push((height, state_hash));
        } else {
            blocks.truncated |= below_limit > 0;
            break;
        }
    }
    blocks.above.reverse();
    blocks.window.reverse();

    Ok(blocks)
}

/////////////////////
// answers by block //
/////////////////////

/// Events (or actions) that the token account `pk` emitted in `block`, in
/// the order of the block: by command, then by account update (depth-first),
/// then by position in the account update. Failed commands emit nothing
pub fn emitted_data(
    block: &PrecomputedBlockV2,
    pk: &PublicKey,
    token: &TokenAddress,
    kind: Emitted,
) -> anyhow::Result<Vec<EmittedData>> {
    let is_account =
        |update: &AccountUpdate| update.body.public_key == *pk && update.body.token_id == *token;
    let mut emitted = vec![];

    for (sequence_number, command) in commands_with_sequence_number(&block.staged_ledger_diff) {
        let UserCommandData::ZkappCommandData(zkapp) = &command.data.1 else {
            continue;
        };
        if !CommandStatusData::from_transaction_status_v2(&command.status).is_applied() {
            continue;
        }

        let updates = flatten_account_updates(&zkapp.account_updates);
        if !updates.iter().any(|update| is_account(update)) {
            continue;
        }
        if updates.len() > UPDATE_ID_RADIX as usize {
            bail!("zkApp command with {} account updates", updates.len());
        }

        let update_ids: Vec<u32> = (0..updates.len() as u32)
            .map(|index| sequence_number * UPDATE_ID_RADIX + index)
            .collect();
        let hash = UserCommandWithStatus::V2(Box::new(command.clone()))
            .txn_hash()?
            .to_string();

        for (update, update_id) in updates.iter().zip(&update_ids) {
            if !is_account(update) {
                continue;
            }
            let field_arrays: Vec<&Vec<String>> = match kind {
                Emitted::Events => update.body.events.iter().map(|e| &e.0).collect(),
                Emitted::Actions => update.body.actions.iter().map(|a| &a.0).collect(),
            };

            // the archive gives no entry for an event with no field element
            for fields in field_arrays.into_iter().filter(|fields| !fields.is_empty()) {
                emitted.push(EmittedData {
                    account_update_id: update_id.to_string(),
                    transaction_info: TransactionInfo {
                        status: "applied".to_string(),
                        hash: hash.clone(),
                        memo: zkapp.memo.clone(),
                        authorization_kind: authorization_kind(&update.body.authorization_kind),
                        sequence_number,
                        zkapp_account_update_ids: update_ids.iter().copied().map(Some).collect(),
                    },
                    data: fields
                        .iter()
                        .map(|field| field_to_decimal(field))
                        .collect::<anyhow::Result<_>>()?,
                });
            }
        }
    }

    Ok(emitted)
}

/// The five action states of the token account `pk` after `block`, as decimal
/// text. `None` if the block did not access the account, or the account is
/// not a zkApp account
pub fn action_states(
    block: &PrecomputedBlockV2,
    pk: &PublicKey,
    token: &TokenAddress,
) -> anyhow::Result<Option<[String; 5]>> {
    let zkapp = block
        .accounts_accessed
        .iter()
        .find(|(_, account)| account.public_key == *pk && account.token_id == *token)
        .and_then(|(_, account)| account.zkapp.as_ref());

    match zkapp {
        Some(zkapp) => {
            let mut states: [String; 5] = Default::default();
            for (state, action_state) in states.iter_mut().zip(&zkapp.action_state) {
                *state = field_to_decimal(&action_state.0)?;
            }
            Ok(Some(states))
        }
        None => Ok(None),
    }
}

/// Block data of an archive-node-api compatible answer
pub fn block_info(block: &PrecomputedBlockV2, heights: ChainHeights) -> ArchiveBlockInfo {
    let height = block.blockchain_length.0;
    let body = &block.protocol_state.body;
    let chain_status = if heights.is_canonical(height) {
        "canonical"
    } else {
        "pending"
    };

    ArchiveBlockInfo {
        height,
        state_hash: block.state_hash.0.clone(),
        parent_hash: block.protocol_state.previous_state_hash.0.clone(),
        ledger_hash: body
            .blockchain_state
            .staged_ledger_hash
            .non_snark
            .ledger_hash
            .0
            .clone(),
        chain_status: chain_status.to_string(),
        timestamp: body.blockchain_state.timestamp.0.to_string(),
        global_slot_since_hardfork: body
            .consensus_state
            .curr_global_slot_since_hard_fork
            .slot_number
            .0,
        global_slot_since_genesis: body.consensus_state.global_slot_since_genesis.0,
        distance_from_max_block_height: heights.pending.saturating_sub(height),
    }
}

/// Each user command of the block with its sequence number: its position in
/// the transactions of the block. The transactions of a block are, for each
/// part of the staged ledger diff: the user commands, then the internal
/// commands (coinbase and fee transfers). Thus the user commands of the second
/// part come after the internal commands of the first part
fn commands_with_sequence_number(diff: &StagedLedgerDiff) -> Vec<(u32, &UserCommand)> {
    let parts: Vec<_> = diff.diff.iter().flatten().collect();
    let first = first_sequence_numbers(
        parts
            .iter()
            .map(|part| (part.commands.len(), part.internal_command_statuses.len())),
    );

    parts
        .iter()
        .zip(first)
        .flat_map(|(part, first)| {
            part.commands
                .iter()
                .enumerate()
                .map(move |(index, command)| (first + index as u32, command))
        })
        .collect()
}

/// Sequence number of the first user command of each part of a staged ledger
/// diff, from the numbers of `(user commands, internal commands)` of each part
fn first_sequence_numbers(parts: impl Iterator<Item = (usize, usize)>) -> Vec<u32> {
    let mut next = 0;

    parts
        .map(|(commands, internal_commands)| {
            let first = next;
            next += (commands + internal_commands) as u32;
            first
        })
        .collect()
}

/// Account updates of a zkApp command in depth-first order: an account
/// update, then its calls
fn flatten_account_updates(updates: &[AccountUpdates]) -> Vec<&AccountUpdate> {
    fn add<'a>(elt: &'a Elt, flat: &mut Vec<&'a AccountUpdate>) {
        flat.push(&elt.account_update);
        for call in &elt.calls {
            add(&call.elt, flat);
        }
    }

    let mut flat = vec![];
    for update in updates {
        add(&update.elt, &mut flat);
    }
    flat
}

/// `Proof`, `Signature` or `None_given`, as the block and the archive write
/// it
fn authorization_kind(authorization: &Authorization) -> String {
    use Authorization::*;

    match authorization {
        NoneGiven((kind,)) | Either((kind,)) | Proof((kind,)) | Signature((kind,)) => kind.clone(),
        Proof_((kind, _)) | Signature_((kind, _)) => match kind {
            ProofOrSignature::Proof => "Proof".to_string(),
            ProofOrSignature::Signature => "Signature".to_string(),
        },
    }
}

/// A field element as decimal text. Blocks write field elements as `0x` and
/// big-endian hexadecimal digits; the archive-node-api writes decimal text
fn field_to_decimal(field: &str) -> anyhow::Result<String> {
    let value = match field.strip_prefix("0x") {
        Some(hex) => num::BigUint::parse_bytes(hex.as_bytes(), 16),
        None => num::BigUint::parse_bytes(field.as_bytes(), 10),
    };

    value
        .map(|value| value.to_string())
        .ok_or_else(|| anyhow!("malformed field element {field:?}"))
}

impl ChainHeights {
    fn is_canonical(&self, height: u32) -> bool {
        height <= self.canonical
    }
}

impl Window {
    /// The block range of a query, with the rules of the archive-node-api. A
    /// height of 0 is the same as no height, as in the archive-node-api
    pub fn new(from: Option<u32>, to: Option<u32>, best_tip: u32) -> Result<Self, String> {
        let from = from.filter(|from| *from != 0);
        let to = to.filter(|to| *to != 0);

        if let (Some(from), Some(to)) = (from, to) {
            if to < from {
                return Err("to must be greater than from".to_string());
            }
            if to - from > BLOCK_RANGE_SIZE {
                return Err(format!(
                    "The block range is too large. The maximum range is {BLOCK_RANGE_SIZE}"
                ));
            }
        }

        Ok(match (from, to) {
            (Some(from), to) => {
                let max = from.saturating_add(BLOCK_RANGE_SIZE);
                Self {
                    from,
                    to: to.map_or(max, |to| to.min(max)),
                }
            }
            (None, Some(to)) => Self {
                from: to.saturating_sub(BLOCK_RANGE_SIZE),
                to,
            },
            // the last blocks, with the best tip
            (None, None) => Self {
                from: best_tip.saturating_sub(BLOCK_RANGE_SIZE),
                to: best_tip.saturating_add(1),
            },
        })
    }
}

///////////////////////////
// action state boundary //
///////////////////////////

/// `fromActionState` keeps the blocks at and after the boundary.
/// `endActionState` keeps the blocks at and before the boundary
fn keeps(argument: BoundaryArgument, boundary: Option<Boundary>, height: u32) -> bool {
    match (argument, boundary) {
        (_, None) | (BoundaryArgument::From, Some(Boundary::BeforeWindow)) => true,
        (BoundaryArgument::End, Some(Boundary::BeforeWindow)) => false,
        (BoundaryArgument::From, Some(Boundary::At(boundary))) => height >= boundary,
        (BoundaryArgument::End, Some(Boundary::At(boundary))) => height <= boundary,
    }
}

impl BoundaryArgument {
    fn name(&self) -> &'static str {
        match self {
            Self::From => "fromActionState",
            Self::End => "endActionState",
        }
    }
}

impl<L> BoundarySearch<'_, L>
where
    L: FnMut(&StateHash) -> anyhow::Result<[String; 5]>,
{
    /// Finds where the account got the action state `value`, as
    /// `resolveBoundaryHeight` of the archive-node-api does: the boundary is
    /// the lowest block after which the first action state of the account
    /// is `value`.
    ///
    /// An account's action state changes only in a block that holds an
    /// action of the account, and the second action state after such a block
    /// is the first action state before it. Thus the blocks with actions of
    /// the account are sufficient for the search.
    fn resolve(
        &mut self,
        argument: BoundaryArgument,
        value: &str,
    ) -> async_graphql::Result<Boundary> {
        let value =
            field_to_decimal(value).map_err(|_| self.not_an_action_state(argument, value))?;

        // the account got the state in the window
        if let Some((height, _)) = self.window_states.iter().find(|(_, s)| s[0] == value) {
            return Ok(Boundary::At(*height));
        }

        // the account had the state when the window began
        if self.state_before_window()?.as_deref() == Some(value.as_str()) {
            return match (argument, self.blocks.below.first()) {
                // the account got the state below the window: all the actions
                // at and before the boundary are out of the window
                (BoundaryArgument::End, Some((height, _))) => {
                    Err(self.out_of_range(argument, &value, Some(*height)))
                }
                _ => Ok(Boundary::BeforeWindow),
            };
        }

        // above the window
        for (height, state_hash) in &self.blocks.above {
            if (self.load)(state_hash)?[0] == value {
                return Ok(Boundary::At(*height));
            }
        }

        // below the window, and the account emitted actions between the
        // boundary and the window
        let mut state_before_oldest = None;
        for (height, state_hash) in &self.blocks.below {
            let [one, two, ..] = (self.load)(state_hash)?;
            if one == value {
                return Err(self.out_of_range(argument, &value, Some(*height)));
            }
            state_before_oldest = Some(two);
        }
        if self.blocks.truncated {
            return Err(async_graphql::Error::new(format!(
                "{} {value} was not found in the {MAX_BLOCKS_PER_QUERY} blocks with actions of \
                 account {} that are nearest to the block range. Use a block range (from, to) \
                 nearer to the action state",
                argument.name(),
                self.address
            )));
        }
        if state_before_oldest.as_deref() == Some(value.as_str()) {
            return Err(self.out_of_range(argument, &value, None));
        }

        Err(self.not_an_action_state(argument, &value))
    }

    /// The first action state of the account when the window began
    fn state_before_window(&mut self) -> anyhow::Result<Option<String>> {
        if let Some((_, [_, before, ..])) = self.window_states.first() {
            return Ok(Some(before.clone()));
        }
        if let Some((_, state_hash)) = self.blocks.below.first() {
            let [after, ..] = (self.load)(state_hash)?;
            return Ok(Some(after));
        }
        if let Some((_, state_hash)) = self.blocks.above.first() {
            let [_, before, ..] = (self.load)(state_hash)?;
            return Ok(Some(before));
        }

        // no action of the account in the store: the state did not change
        Ok(self.ledger_state.clone())
    }

    fn not_an_action_state(&self, argument: BoundaryArgument, value: &str) -> async_graphql::Error {
        async_graphql::Error::new(format!(
            "{} {value} is not an action state of account {}",
            argument.name(),
            self.address
        ))
    }

    fn out_of_range(
        &self,
        argument: BoundaryArgument,
        value: &str,
        height: Option<u32>,
    ) -> async_graphql::Error {
        let (position, retry) = match height {
            Some(height) => (
                format!("is at block height {height}, which is"),
                format!(" Retry with from: {height}"),
            ),
            None => ("is".to_string(), " Retry with a lower from".to_string()),
        };

        async_graphql::Error::new(format!(
            "{} {value} {position} below the queried block range starting at {}, and this account \
             emitted actions in between. The answer would be missing them.{retry} (at most \
             {BLOCK_RANGE_SIZE} blocks per query, so paginate if needed).",
            argument.name(),
            self.window.from
        ))
    }
}

/////////////////
// conversions //
/////////////////

impl From<EmittedData> for EventData {
    fn from(value: EmittedData) -> Self {
        Self {
            account_update_id: value.account_update_id,
            transaction_info: Some(value.transaction_info),
            data: value.data.into_iter().map(Some).collect(),
        }
    }
}

impl From<EmittedData> for ActionData {
    fn from(value: EmittedData) -> Self {
        Self {
            account_update_id: value.account_update_id,
            transaction_info: Some(value.transaction_info),
            data: value.data.into_iter().map(Some).collect(),
        }
    }
}

impl From<[String; 5]> for ActionStates {
    fn from([one, two, three, four, five]: [String; 5]) -> Self {
        Self {
            action_state_one: Some(one),
            action_state_two: Some(two),
            action_state_three: Some(three),
            action_state_four: Some(four),
            action_state_five: Some(five),
        }
    }
}

#[cfg(test)]
mod tests;
