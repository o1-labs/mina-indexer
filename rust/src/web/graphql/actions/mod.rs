//! GraphQL `actions` endpoint
//!
//! The endpoint has two forms:
//! - `actions(input: ...)`: the archive-node-api form. One row for each block,
//!   with `blockInfo`, `actionData` and `actionState` (see
//!   [`super::archive_compat`]).
//! - `actions(query: ...)`: the indexer form. One row for each field element,
//!   with `action`, `txn` and `block`.
//!
//! A row holds only the fields of the form that the query uses. The other
//! fields are null (`actionState` is not null, but its five fields are).

use super::{
    archive_compat::{
        self, ActionData, ActionFilterOptionsInput, ActionStates, ActionsOfBlock, ArchiveBlockInfo,
        TransactionInfo,
    },
    block::BlockInfo,
    db,
    txn::TxnInfo,
};
use crate::{
    base::public_key::PublicKey,
    block::store::BlockStore,
    canonicity::store::CanonicityStore,
    command::store::UserCommandStore,
    ledger::token::TokenAddress,
    mina_blocks::v2::zkapp::action_state::ActionStateWithMeta,
    store::{zkapp::actions::ZkappActionStore, IndexerStore},
    utility::store::zkapp::actions::zkapp_action_index,
};
use async_graphql::{Context, Enum, InputObject, Object, Result, SimpleObject};
use speedb::Direction;

#[derive(InputObject, Debug)]
pub struct ActionsQueryInput {
    /// Input public key
    pub public_key: String,

    /// Input token address
    pub token: Option<String>,

    /// Input start block height
    pub start_block_height: Option<u32>,

    /// Input end block height
    pub end_block_height: Option<u32>,

    /// Input start action index
    pub start_action_index: Option<u32>,

    /// Input end action index
    pub end_action_index: Option<u32>,
}

#[derive(Default, Enum, Copy, Clone, Debug, Eq, PartialEq)]
pub enum ActionsSortByInput {
    #[default]
    BlockHeightDesc,
    BlockHeightAsc,
}

/// Actions of one block (`input` argument), or one action field element
/// (`query` argument)
#[derive(SimpleObject, Debug)]
#[graphql(name = "ActionOutput")]
pub struct Action {
    /// Block of the actions. Only with the `input` argument
    pub block_info: Option<ArchiveBlockInfo>,

    /// Always null, as in the archive-node-api. Each element of `actionData`
    /// holds its `transactionInfo`
    pub transaction_info: Option<TransactionInfo>,

    /// Actions of the account in the block. Only with the `input` argument
    pub action_data: Option<Vec<Option<ActionData>>>,

    /// The account's action states after the block. With the `query`
    /// argument, the five states are null
    pub action_state: ActionStates,

    /// Value action data. Only with the `query` argument
    pub action: Option<String>,

    /// Value action txn. Only with the `query` argument
    pub txn: Option<TxnInfo>,

    /// Value action block. Only with the `query` argument
    pub block: Option<BlockInfo>,
}

#[derive(Default)]
pub struct ActionsQueryRoot;

#[Object]
impl ActionsQueryRoot {
    /// Actions of a zkApp account.
    ///
    /// Give exactly one of `input` and `query`. `input` gives the
    /// archive-node-api answer: one row for each block, with `blockInfo`,
    /// `actionData` and `actionState`. `query` gives one row for each action
    /// field element, with `action`, `txn` and `block`; `sortBy`, `limit` and
    /// `offset` apply only to `query`.
    // Cache for 1 hour
    #[graphql(cache_control(max_age = 3600))]
    async fn actions(
        &self,
        ctx: &Context<'_>,
        input: Option<ActionFilterOptionsInput>,
        query: Option<ActionsQueryInput>,
        sort_by: Option<ActionsSortByInput>,
        #[graphql(default = 100)] limit: usize,
        // `offset`: matching actions to skip before `limit`. Pair with
        // `actionsCount(query)` for total-count / page math.
        #[graphql(default = 0)] offset: usize,
    ) -> Result<Option<Vec<Option<Action>>>> {
        let db = db(ctx);

        let actions = match (input, query) {
            (Some(input), None) => archive_compat::actions(db, &input)?
                .into_iter()
                .map(Action::from)
                .collect::<Vec<_>>(),
            (None, Some(query)) => query_actions(db, &query, sort_by, limit, offset)?,
            _ => return Err(async_graphql::Error::new(archive_compat::ONE_ARGUMENT)),
        };

        Ok(Some(actions.into_iter().map(Some).collect()))
    }

    /// Total actions matching `query` -- the count companion to `actions`. Applies
    /// the same `matches` filter over the same iterator, without building each
    /// `Action` (which does per-action block/command lookups), so it stays cheap.
    #[graphql(cache_control(max_age = 3600))]
    async fn actions_count(&self, ctx: &Context<'_>, query: ActionsQueryInput) -> Result<u32> {
        let db = db(ctx);
        let (public_key, token) = query.validate()?;

        let mut count = 0u32;
        for (key, value) in db
            .actions_iterator(&public_key, &token, None, Direction::Forward)
            .flatten()
        {
            let index = zkapp_action_index(&key);
            let action: ActionStateWithMeta = serde_json::from_slice(&value)?;
            if query.matches(&action, index) {
                count += 1;
            }
        }
        Ok(count)
    }
}

/// The `query` form of `actions`: one row for each action field element
fn query_actions(
    db: &IndexerStore,
    query: &ActionsQueryInput,
    sort_by: Option<ActionsSortByInput>,
    limit: usize,
    offset: usize,
) -> Result<Vec<Action>> {
    let limit = limit.min(crate::constants::GRAPHQL_MAX_PAGE_SIZE);

    let (public_key, token) = query.validate()?;

    let direction = match sort_by.unwrap_or_default() {
        ActionsSortByInput::BlockHeightAsc => Direction::Forward,
        ActionsSortByInput::BlockHeightDesc => Direction::Reverse,
    };
    let index = match direction {
        Direction::Forward => query.start_action_index,
        Direction::Reverse => query.end_action_index,
    };

    let mut actions = Vec::with_capacity(limit);
    let mut skipped = 0;
    for (key, value) in db
        .actions_iterator(&public_key, &token, index, direction)
        .flatten()
    {
        if actions.len() >= limit {
            break;
        }

        let index = zkapp_action_index(&key);
        let action: ActionStateWithMeta = serde_json::from_slice(&value)?;

        if query.matches(&action, index) {
            if skipped < offset {
                skipped += 1;
                continue;
            }
            actions.push(Action::new(db, action)?);
        }
    }

    Ok(actions)
}

impl Action {
    fn new(db: &IndexerStore, action: ActionStateWithMeta) -> async_graphql::Result<Self> {
        // These lookups reference the block/command the action came from, so they
        // should always resolve; return a GraphQL error rather than panicking if
        // the store is ever inconsistent (e.g. the block was pruned).
        let canonicity = db
            .get_block_canonicity(&action.state_hash)?
            .ok_or_else(|| {
                async_graphql::Error::new(format!("no canonicity for {}", action.state_hash))
            })?
            .to_string();
        let global_slot = db
            .get_block_global_slot(&action.state_hash)?
            .ok_or_else(|| {
                async_graphql::Error::new(format!("no global slot for {}", action.state_hash))
            })?;

        let cmd = db
            .get_user_command_state_hash(&action.txn_hash, &action.state_hash)?
            .ok_or_else(|| {
                async_graphql::Error::new(format!(
                    "no command {} in {}",
                    action.txn_hash, action.state_hash
                ))
            })?;
        let memo = cmd.command.memo();
        let status = format!("{:?}", cmd.status);

        Ok(Self {
            block_info: None,
            transaction_info: None,
            action_data: None,
            action_state: ActionStates::default(),
            action: Some(action.action.0),
            txn: Some(TxnInfo {
                memo,
                status,
                txn_hash: action.txn_hash.to_string(),
            }),
            block: Some(BlockInfo {
                canonicity,
                global_slot,
                state_hash: action.state_hash.0,
                height: action.block_height,
            }),
        })
    }
}

impl From<ActionsOfBlock> for Action {
    fn from(value: ActionsOfBlock) -> Self {
        Self {
            block_info: Some(value.block_info),
            transaction_info: None,
            action_data: Some(value.data.into_iter().map(|a| Some(a.into())).collect()),
            action_state: value.action_states.into(),
            action: None,
            txn: None,
            block: None,
        }
    }
}

impl ActionsQueryInput {
    /// Validate + parse the public key and token, shared by `actions` and
    /// `actionsCount` so both reject the same inputs identically.
    fn validate(&self) -> Result<(PublicKey, TokenAddress)> {
        let public_key = PublicKey::new(&self.public_key).map_err(|_| {
            async_graphql::Error::new(format!("Invalid public key: {}", &self.public_key))
        })?;
        let token = match self.token.as_ref() {
            Some(token) => TokenAddress::new(token)
                .ok_or_else(|| async_graphql::Error::new(format!("Invalid token: {}", token)))?,
            None => TokenAddress::default(),
        };
        Ok((public_key, token))
    }

    fn matches(&self, action: &ActionStateWithMeta, index: u32) -> bool {
        let Self {
            public_key: _,
            token: _,
            start_block_height,
            end_block_height,
            start_action_index,
            end_action_index,
        } = self;

        // block height
        if let Some(start_block_height) = start_block_height {
            if action.block_height < *start_block_height {
                return false;
            }
        }

        if let Some(end_block_height) = end_block_height {
            if action.block_height >= *end_block_height {
                return false;
            }
        }

        // index
        if let Some(start_action_index) = start_action_index {
            if index < *start_action_index {
                return false;
            }
        }

        if let Some(end_action_index) = end_action_index {
            if index >= *end_action_index {
                return false;
            }
        }

        true
    }
}
