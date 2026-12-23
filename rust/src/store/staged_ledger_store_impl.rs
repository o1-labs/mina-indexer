//! Staged ledger store impl

use super::{column_families::ColumnFamilyHelpers, fixed_keys::FixedKeys, IndexerStore};
use crate::{
    base::{public_key::PublicKey, state_hash::StateHash},
    block::store::BlockStore,
    canonicity::store::CanonicityStore,
    constants::*,
    event::{db::*, store::EventStore, IndexerEvent},
    ledger::{
        account::Account,
        diff::LedgerDiff,
        store::{
            best::BestLedgerStore,
            staged::{StagedLedgerStore, StateHashWithHeight},
        },
        token::{account::TokenAccount, Token, TokenAddress, TokenSymbol},
        Ledger, LedgerHash,
    },
    store::{zkapp::tokens::ZkappTokenStore, Result},
    utility::store::ledger::staged::{
        split_staged_account_balance_sort_key, staged_account_balance_sort_key, staged_account_key,
    },
};
use anyhow::bail;
use log::{error, trace};
use speedb::{DBIterator, Direction, IteratorMode, WriteBatch};
use std::collections::{HashMap, HashSet};

impl StagedLedgerStore for IndexerStore {
    fn get_staged_account(
        &self,
        pk: &PublicKey,
        token: &TokenAddress,
        state_hash: &StateHash,
    ) -> Result<Option<Account>> {
        trace!("Getting {} staged ledger {} account", pk, state_hash);

        // Fast path: an account with no stored staged copy anywhere AND absent
        // from the best ledger has never existed -- skip the walk.
        //
        // We must NOT give up merely because the pk's first stored staged copy
        // is above the query height (or absent). An account created after
        // genesis and below the first cadence snapshot has no stored staged
        // copy yet but still exists, and the reconstruction below builds it
        // from block diffs. Querying below its creation height returns `None`
        // naturally: no diff on the walked range creates it. (Issue #89.)
        if self.get_pk_min_staged_ledger_block(pk)?.is_none()
            && self.get_best_account(pk, token)?.is_none()
        {
            return Ok(None);
        }

        // Reconstruct the account from the nearest stored staged copy on the
        // canonical ancestry, applying each intervening block's diff forward.
        let mut apply_block_diffs = vec![];
        let mut curr_state_hash = state_hash.clone();

        while self
            .database
            .get_cf(
                self.staged_ledger_accounts_cf(),
                staged_account_key(&curr_state_hash, token, pk),
            )?
            .is_none()
        {
            // A full staged ledger is stored here and the account is not in it:
            // it did not exist yet, so a diff collected above creates it. Stop
            // and reconstruct it from an empty base, as at the genesis base.
            // Walking on to genesis would parse every block diff on the way,
            // for each account created since the last stored ledger.
            if self
                .database
                .get_cf(
                    self.staged_ledgers_persisted_cf(),
                    curr_state_hash.0.as_bytes(),
                )?
                .is_some()
            {
                break;
            }

            match self.get_block_parent_hash(&curr_state_hash)? {
                Some(parent_hash) => {
                    apply_block_diffs.push(curr_state_hash.clone());
                    curr_state_hash = parent_hash;
                }
                // No parent in the store. If we have reached the genesis base,
                // the account is not among the genesis accounts, so it was
                // created after genesis by one of the diffs collected above --
                // reconstruct it from an empty base. (The genesis staged ledger
                // is keyed under the genesis *prev* state hash, which the walk
                // reaches as the genesis block's parent; a genesis account is
                // found there and never reaches this arm.) Any other missing
                // parent is a genuinely broken chain.
                None if is_genesis_prev_state_hash(&curr_state_hash) => break,
                None => bail!("Block {} missing parent from store", curr_state_hash),
            }
        }

        apply_block_diffs.reverse();

        // Base: the stored staged account we stopped on, or `None` when we
        // broke at the genesis base for a post-genesis account (created by a
        // diff below). A corrupt stored account or a store error fails the
        // query closed (a GraphQL/HTTP error) rather than panicking the worker.
        let mut staged_account = match self.database.get_cf(
            self.staged_ledger_accounts_cf(),
            staged_account_key(&curr_state_hash, token, pk),
        )? {
            Some(bytes) => Some(serde_json::from_slice::<Account>(&bytes)?),
            None => None,
        };

        for state_hash in &apply_block_diffs {
            if let Some(diff) = self.get_block_ledger_diff(state_hash)? {
                staged_account = Account::reconstruct_step(staged_account, pk, token, &diff);
            }
        }

        Ok(staged_account)
    }

    fn get_staged_accounts(
        &self,
        accounts: &HashSet<(PublicKey, TokenAddress)>,
        state_hash: &StateHash,
    ) -> Result<HashMap<(PublicKey, TokenAddress), Option<Account>>> {
        trace!(
            "Getting {} staged ledger {} accounts",
            accounts.len(),
            state_hash
        );

        // Same rules as `get_staged_account`, for all accounts in one walk: an
        // account's base is its stored staged copy at the nearest block, or
        // none at a stored full ledger without it (or at the genesis base); the
        // diffs of the blocks above its base then apply to it, oldest first.
        let mut staged = HashMap::with_capacity(accounts.len());
        let mut pending: HashSet<(PublicKey, TokenAddress)> = HashSet::new();
        for (pk, token) in accounts {
            // the fast path of `get_staged_account`: never existed
            if self.get_pk_min_staged_ledger_block(pk)?.is_none()
                && self.get_best_account(pk, token)?.is_none()
            {
                staged.insert((pk.clone(), token.clone()), None);
            } else {
                pending.insert((pk.clone(), token.clone()));
            }
        }

        // blocks above the walk position, newest first; an account's base depth
        // is the number of these blocks whose diffs apply to it
        let mut walked: Vec<StateHash> = vec![];
        let mut base_depth: HashMap<(PublicKey, TokenAddress), usize> = HashMap::new();
        let mut curr_state_hash = state_hash.clone();
        while !pending.is_empty() {
            let mut found = vec![];
            for key in pending.iter() {
                if let Some(bytes) = self.database.get_cf(
                    self.staged_ledger_accounts_cf(),
                    staged_account_key(&curr_state_hash, &key.1, &key.0),
                )? {
                    found.push((key.clone(), serde_json::from_slice::<Account>(&bytes)?));
                }
            }
            for (key, account) in found {
                pending.remove(&key);
                base_depth.insert(key.clone(), walked.len());
                staged.insert(key, Some(account));
            }
            if pending.is_empty() {
                break;
            }

            let at_base = self
                .database
                .get_cf(
                    self.staged_ledgers_persisted_cf(),
                    curr_state_hash.0.as_bytes(),
                )?
                .is_some();
            let parent = if at_base {
                None
            } else {
                self.get_block_parent_hash(&curr_state_hash)?
            };

            match parent {
                Some(parent_hash) => {
                    walked.push(curr_state_hash.clone());
                    curr_state_hash = parent_hash;
                }
                None if at_base || is_genesis_prev_state_hash(&curr_state_hash) => {
                    for key in pending.drain() {
                        base_depth.insert(key.clone(), walked.len());
                        staged.insert(key, None);
                    }
                }
                None => bail!("Block {} missing parent from store", curr_state_hash),
            }
        }

        // apply each walked block's diff once, oldest first, to the accounts
        // based below it that the diff touches
        for (depth, block_hash) in walked.iter().enumerate().rev() {
            if !base_depth.values().any(|base| *base > depth) {
                continue;
            }
            if let Some(diff) = self.get_block_ledger_diff(block_hash)? {
                let touched: HashSet<(PublicKey, TokenAddress)> = diff
                    .account_diffs
                    .iter()
                    .flatten()
                    .map(|acct_diff| (acct_diff.public_key(), acct_diff.token()))
                    .filter(|key| base_depth.get(key).is_some_and(|base| *base > depth))
                    .collect();
                for (pk, token) in touched {
                    let key = (pk, token);
                    let base = staged.remove(&key).flatten();
                    let account = Account::reconstruct_step(base, &key.0, &key.1, &diff);
                    staged.insert(key, account);
                }
            }
        }

        Ok(staged)
    }

    fn get_staged_account_display(
        &self,
        pk: &PublicKey,
        token: &TokenAddress,
        state_hash: &StateHash,
    ) -> Result<Option<Account>> {
        trace!("Display {} staged ledger {} account", pk, state_hash);

        if let Some(staged_acct) = self.get_staged_account(pk, token, state_hash)? {
            return Ok(Some(staged_acct.deduct_mina_account_creation_fee()));
        }

        Ok(None)
    }

    fn get_staged_account_block_height(
        &self,
        pk: &PublicKey,
        token: &TokenAddress,
        block_height: u32,
    ) -> Result<Option<Account>> {
        trace!(
            "Getting {} staged ledger account block height {}",
            pk,
            block_height,
        );

        let state_hash =
            if let Some(state_hash) = self.get_canonical_hash_at_height(block_height)? {
                state_hash
            } else {
                bail!("Missing canonical block at height {}", block_height)
            };

        self.get_staged_account(pk, token, &state_hash)
    }

    fn set_staged_account(
        &self,
        pk: &PublicKey,
        token: &TokenAddress,
        state_hash: &StateHash,
        block_height: u32,
        account: &Account,
    ) -> Result<()> {
        let account_serde_bytes = serde_json::to_vec(account)?;
        self.set_staged_account_raw_bytes(
            pk,
            token,
            state_hash,
            account.balance.0,
            block_height,
            &account_serde_bytes,
        )
    }

    fn set_staged_account_raw_bytes(
        &self,
        pk: &PublicKey,
        token: &TokenAddress,
        state_hash: &StateHash,
        balance: u64,
        block_height: u32,
        account_serde_bytes: &[u8],
    ) -> Result<()> {
        trace!(
            "Setting staged account pk {} token {} height {} state hash {}",
            pk,
            token,
            block_height,
            state_hash,
        );

        // update pk min block height
        let pk_min_block = self.get_pk_min_staged_ledger_block(pk)?;
        if pk_min_block.is_none() || block_height < pk_min_block.unwrap().blockchain_length {
            self.set_pk_min_staged_ledger_block(
                pk,
                &StateHashWithHeight {
                    state_hash: state_hash.clone(),
                    blockchain_length: block_height,
                },
            )?;
        }

        // the sort key carries the balance, so a re-write at a new balance
        // lands beside the old key rather than on it
        self.delete_staged_account_balance_sort_key(pk, token, state_hash)?;

        // store staged ledger account bytes
        self.database.put_cf(
            self.staged_ledger_accounts_cf(),
            staged_account_key(state_hash, token, pk),
            account_serde_bytes,
        )?;

        // sort staged ledger account bytes
        self.database.put_cf(
            self.staged_ledger_account_balance_sort_cf(),
            staged_account_balance_sort_key(state_hash, token, balance, pk),
            account_serde_bytes,
        )?;

        Ok(())
    }

    fn remove_staged_account(
        &self,
        pk: &PublicKey,
        token: &TokenAddress,
        state_hash: &StateHash,
        block_height: u32,
    ) -> Result<()> {
        trace!(
            "Removing staged account pk {} token {} height {} state hash {}",
            pk,
            token,
            block_height,
            state_hash,
        );

        // update pk min block height
        self.database
            .delete_cf(self.staged_ledger_accounts_min_block_cf(), pk.0.as_bytes())?;

        // sort staged ledger account bytes -- keyed by the balance the account
        // was stored under, which is only knowable from the stored account
        self.delete_staged_account_balance_sort_key(pk, token, state_hash)?;

        // store staged ledger account bytes
        self.database.delete_cf(
            self.staged_ledger_accounts_cf(),
            staged_account_key(state_hash, token, pk),
        )?;

        Ok(())
    }

    fn get_pk_min_staged_ledger_block(
        &self,
        pk: &PublicKey,
    ) -> Result<Option<StateHashWithHeight>> {
        trace!("Getting pk min staged ledger block height {}", pk);

        match self
            .database
            .get_cf(self.staged_ledger_accounts_min_block_cf(), pk.0.as_bytes())?
        {
            Some(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
            None => Ok(None),
        }
    }

    fn set_pk_min_staged_ledger_block(
        &self,
        pk: &PublicKey,
        block_info: &StateHashWithHeight,
    ) -> Result<()> {
        trace!(
            "Setting min staged ledger block height {} hash {} pk {}",
            block_info.blockchain_length,
            block_info.state_hash,
            pk,
        );

        Ok(self.database.put_cf(
            self.staged_ledger_accounts_min_block_cf(),
            pk.0.as_bytes(),
            serde_json::to_vec(block_info)?,
        )?)
    }

    fn add_staged_ledger_hash(
        &self,
        ledger_hash: &LedgerHash,
        state_hash: &StateHash,
    ) -> Result<bool> {
        trace!(
            "Adding staged ledger hash\n  state_hash:  {}\n  ledger_hash: {}",
            state_hash,
            ledger_hash,
        );

        let is_new = self
            .database
            .get_cf(self.staged_ledgers_persisted_cf(), state_hash.0.as_bytes())?
            .is_none();

        // record persistence
        if is_new {
            self.database.put_cf(
                self.staged_ledgers_persisted_cf(),
                state_hash.0.as_bytes(),
                b"",
            )?;
        }

        Ok(is_new)
    }

    fn add_staged_ledger_at_state_hash(
        &self,
        state_hash: &StateHash,
        ledger: &Ledger,
        block_height: u32,
    ) -> Result<()> {
        trace!("Adding staged ledger at state hash {}", state_hash);

        // add staged accounts
        for (token, token_ledger) in ledger.tokens.iter() {
            for (pk, account) in token_ledger.accounts.iter() {
                self.set_staged_account(pk, token, state_hash, block_height, account)?;
            }
        }

        // index on state hash & add new ledger event
        if state_hash.0 == MAINNET_GENESIS_PREV_STATE_HASH
            && self
                .add_staged_ledger_hash(
                    &LedgerHash::new_or_panic(MAINNET_GENESIS_LEDGER_HASH.into()),
                    state_hash,
                )
                .unwrap_or(false)
        {
            self.add_event(&IndexerEvent::Db(DbEvent::Ledger(
                DbLedgerEvent::NewLedger {
                    blockchain_length: 0,
                    state_hash: state_hash.clone(),
                    ledger_hash: LedgerHash::new_or_panic(MAINNET_GENESIS_LEDGER_HASH.into()),
                },
            )))?;
        } else if state_hash.0 == HARDFORK_GENESIS_PREV_STATE_HASH
            && self
                .add_staged_ledger_hash(
                    &LedgerHash::new_or_panic(HARDFORK_GENESIS_LEDGER_HASH.into()),
                    state_hash,
                )
                .unwrap_or(false)
        {
            self.add_event(&IndexerEvent::Db(DbEvent::Ledger(
                DbLedgerEvent::NewLedger {
                    blockchain_length: HARDFORK_GENESIS_BLOCKCHAIN_LENGTH - 1,
                    state_hash: state_hash.clone(),
                    ledger_hash: LedgerHash::new_or_panic(HARDFORK_GENESIS_LEDGER_HASH.into()),
                },
            )))?;
        } else if state_hash.0 == DEVNET_GENESIS_PREV_STATE_HASH
            && self
                .add_staged_ledger_hash(
                    &LedgerHash::new_or_panic(DEVNET_GENESIS_LEDGER_HASH.into()),
                    state_hash,
                )
                .unwrap_or(false)
        {
            self.add_event(&IndexerEvent::Db(DbEvent::Ledger(
                DbLedgerEvent::NewLedger {
                    blockchain_length: DEVNET_GENESIS_BLOCKCHAIN_LENGTH - 1,
                    state_hash: state_hash.clone(),
                    ledger_hash: LedgerHash::new_or_panic(DEVNET_GENESIS_LEDGER_HASH.into()),
                },
            )))?;
        } else if state_hash.0 == MAINNET_MESA_GENESIS_PREV_STATE_HASH
            && self
                .add_staged_ledger_hash(
                    &LedgerHash::new_or_panic(MAINNET_MESA_GENESIS_LEDGER_HASH.into()),
                    state_hash,
                )
                .unwrap_or(false)
        {
            self.add_event(&IndexerEvent::Db(DbEvent::Ledger(
                DbLedgerEvent::NewLedger {
                    blockchain_length: MAINNET_MESA_GENESIS_BLOCKCHAIN_LENGTH - 1,
                    state_hash: state_hash.clone(),
                    ledger_hash: LedgerHash::new_or_panic(MAINNET_MESA_GENESIS_LEDGER_HASH.into()),
                },
            )))?;
        } else {
            match self.get_block_staged_ledger_hash(state_hash)? {
                Some(ledger_hash) => {
                    if self
                        .add_staged_ledger_hash(&ledger_hash, state_hash)
                        .unwrap_or(false)
                    {
                        self.add_event(&IndexerEvent::Db(DbEvent::Ledger(
                            DbLedgerEvent::NewLedger {
                                ledger_hash,
                                state_hash: state_hash.clone(),
                                blockchain_length: self
                                    .get_block_height(state_hash)?
                                    .expect("block height exists"),
                            },
                        )))?;
                    }
                }
                None => {
                    if !is_genesis_prev_state_hash(state_hash) {
                        bail!(
                            "Staged ledger hash block missing from store: {}",
                            state_hash,
                        )
                    }
                }
            }
        }

        // record persistence
        self.database.put_cf(
            self.staged_ledgers_persisted_cf(),
            state_hash.0.as_bytes(),
            b"",
        )?;

        Ok(())
    }

    fn add_genesis_ledger(
        &self,
        state_hash: &StateHash,
        genesis_ledger: &Ledger,
        height: u32,
        genesis_token: Option<&Token>,
    ) -> Result<()> {
        trace!("Adding genesis ledger {} to the store", state_hash);

        // add prev genesis state hash
        let mut known_prev = self.get_known_genesis_prev_state_hashes()?;

        if !known_prev.contains(state_hash) {
            known_prev.push(state_hash.clone());
            self.database.put(
                Self::KNOWN_GENESIS_PREV_STATE_HASHES_KEY,
                serde_json::to_vec(&known_prev)?,
            )?;
        }

        // initialize account balances for best ledger & sorting
        for (token, token_ledger) in genesis_ledger.tokens.iter() {
            for (pk, acct) in token_ledger.accounts.iter() {
                self.update_best_account(pk, token, None, Some(acct.clone()), true)?;
            }
        }

        // initialize account/zkapp/token counts: a fork genesis ledger holds
        // custom token and zkApp accounts too
        let num_mina_accounts = genesis_ledger.mina_account_len() as u32;

        self.set_num_accounts(genesis_ledger.len() as u32)?;
        self.set_num_mina_accounts(num_mina_accounts)?;
        self.set_mina_token_holders_num(num_mina_accounts)?;
        self.set_num_zkapp_accounts(genesis_ledger.zkapp_account_len() as u32)?;
        self.set_num_mina_zkapp_accounts(genesis_ledger.zkapp_mina_account_len() as u32)?;

        // initialize genesis token
        if let Some(token) = genesis_token {
            self.database.put_cf(
                self.zkapp_tokens_symbol_cf(),
                token.token.0.as_bytes(),
                serde_json::to_vec(&TokenSymbol::mina())?,
            )?;

            self.set_token(token)?;
        }

        self.add_staged_ledger_at_state_hash(state_hash, genesis_ledger, height)
    }

    fn get_staged_ledger_at_state_hash(
        &self,
        state_hash: &StateHash,
        memoize: bool,
    ) -> Result<Option<Ledger>> {
        trace!("Getting staged ledger state hash {}", state_hash);

        let mut curr_state_hash = state_hash.clone();
        let mut diffs = vec![];

        // walk chain back to a stored ledger
        // collect diffs to compute the current ledger
        while self
            .database
            .get_cf(
                self.staged_ledgers_persisted_cf(),
                curr_state_hash.0.as_bytes(),
            )?
            .is_none()
        {
            trace!("No staged ledger found for state hash {curr_state_hash}");
            if let Some(diff) = self.get_block_ledger_diff(&curr_state_hash)? {
                diffs.push(diff);

                if let Ok(Some(parent_hash)) = self.get_block_parent_hash(&curr_state_hash) {
                    trace!("Checking for staged ledger state hash {}", parent_hash);
                    curr_state_hash = parent_hash;
                }
            } else {
                if !is_genesis_prev_state_hash(&curr_state_hash) {
                    error!("Block missing from store: {}", curr_state_hash);
                }

                return Ok(None);
            }
        }

        trace!("Found staged ledger state hash {}", curr_state_hash);
        if let Ok(Some(mut ledger)) = self.build_staged_ledger(&curr_state_hash) {
            // apply diffs
            diffs.reverse();

            let diff = LedgerDiff::append_vec(diffs);
            ledger._apply_diff(&diff)?;

            if memoize {
                trace!("Memoizing ledger for block {}", state_hash);

                match self.get_block_height(state_hash)? {
                    Some(block_height) => {
                        self.add_staged_ledger_at_state_hash(state_hash, &ledger, block_height)?
                    }
                    None => bail!("Block missing from store {}", state_hash),
                }
            }

            return Ok(Some(ledger));
        }

        Ok(None)
    }

    fn get_staged_ledger_at_ledger_hash(
        &self,
        ledger_hash: &LedgerHash,
        memoize: bool,
    ) -> Result<Option<Ledger>> {
        trace!("Getting staged ledger hash {}", ledger_hash);

        let key = ledger_hash.0.as_bytes();
        if let Some(state_hash) = self
            .database
            .get_cf(self.staged_ledger_hash_to_block_cf(), key)?
            .map(|bytes| StateHash::from_bytes(&bytes))
            .transpose()?
        {
            if let Some(ledger) = self.get_staged_ledger_at_state_hash(&state_hash, memoize)? {
                return Ok(Some(ledger));
            }
        }

        Ok(None)
    }

    fn get_staged_ledger_at_block_height(
        &self,
        height: u32,
        memoize: bool,
    ) -> Result<Option<Ledger>> {
        trace!("Getting staged ledger at height {}", height);

        self.get_canonical_hash_at_height(height)?
            .map_or(Ok(None), |state_hash| {
                self.get_staged_ledger_at_state_hash(&state_hash, memoize)
            })
    }

    fn set_block_ledger_diff_batch(
        &self,
        state_hash: &StateHash,
        ledger_diff: &LedgerDiff,
        batch: &mut WriteBatch,
    ) -> Result<()> {
        trace!(
            "Setting block ledger diff {}: {:?}",
            state_hash,
            ledger_diff,
        );

        batch.put_cf(
            self.block_ledger_diff_cf(),
            state_hash.0.as_bytes(),
            serde_json::to_vec(ledger_diff)?,
        );
        Ok(())
    }

    fn set_block_staged_ledger_hash_batch(
        &self,
        state_hash: &StateHash,
        staged_ledger_hash: &LedgerHash,
        batch: &mut WriteBatch,
    ) -> Result<()> {
        trace!(
            "Setting block staged ledger hash {}: {}",
            state_hash,
            staged_ledger_hash,
        );

        batch.put_cf(
            self.staged_ledger_hash_to_block_cf(),
            staged_ledger_hash.0.as_bytes(),
            state_hash.0.as_bytes(),
        );
        batch.put_cf(
            self.block_staged_ledger_hash_cf(),
            state_hash.0.as_bytes(),
            staged_ledger_hash.0.as_bytes(),
        );

        Ok(())
    }

    fn get_block_staged_ledger_hash(&self, state_hash: &StateHash) -> Result<Option<LedgerHash>> {
        trace!("Getting block staged ledger hash {}", state_hash);

        self.database
            .get_cf(self.block_staged_ledger_hash_cf(), state_hash.0.as_bytes())?
            .map(LedgerHash::from_bytes)
            .transpose()
    }

    fn get_staged_ledger_block_state_hash(
        &self,
        ledger_hash: &LedgerHash,
    ) -> Result<Option<StateHash>> {
        trace!("Getting staged ledger {} block state hash", ledger_hash);

        Ok(self
            .database
            .get_cf(
                self.staged_ledger_hash_to_block_cf(),
                ledger_hash.0.as_bytes(),
            )?
            .map(StateHash::from_bytes_or_panic))
    }

    fn build_staged_ledger(&self, state_hash: &StateHash) -> Result<Option<Ledger>> {
        trace!("Building staged ledger {}", state_hash);

        let mut ledger = Ledger::new();
        for (key, value) in self
            .staged_ledger_account_balance_iterator(state_hash, Direction::Reverse)
            .flatten()
        {
            if let Some((key_state_hash, token, _, _)) = split_staged_account_balance_sort_key(&key)
            {
                if key_state_hash != *state_hash {
                    // we've gone beyond the desired ledger accounts
                    break;
                }

                let account = serde_json::from_slice(&value)?;
                ledger.insert_account(account, &token);
            } else {
                bail!("Invalid staged ledger account balance sort key");
            }
        }

        Ok(Some(ledger))
    }

    ///////////////
    // Iterators //
    ///////////////

    fn staged_ledger_account_balance_iterator(
        &self,
        state_hash: &StateHash,
        direction: Direction,
    ) -> DBIterator<'_> {
        let mut start = [0; StateHash::LEN + TokenAddress::LEN + 1];
        start[..StateHash::LEN].copy_from_slice(state_hash.0.as_bytes());

        if let Direction::Reverse = direction {
            // need to go beyond all {state_hash}{token}{pk} keys for this
            // staged ledger without going into the "next" staged ledger's data
            start[StateHash::LEN..][..TokenAddress::LEN]
                .copy_from_slice(&TokenAddress::upper_bound());
            start[StateHash::LEN..][TokenAddress::LEN..].copy_from_slice(b"C");
        }

        let mode = IteratorMode::From(&start, direction);
        self.database
            .iterator_cf(self.staged_ledger_account_balance_sort_cf(), mode)
    }
}

impl IndexerStore {
    /// Drop the account's balance-sort key, if it has one.
    ///
    /// Balance is part of the sort key, so writing an account that is already
    /// stored at a different balance does not overwrite its key -- it adds a
    /// second one. [`StagedLedgerStore::build_staged_ledger`] reads only this
    /// column family, descending, letting each account overwrite the last, so a
    /// leftover key serves the *lowest* balance the account was ever written
    /// at. An account gets re-written at the same state hash whenever its
    /// block is applied more than once, which is what a reorg does.
    ///
    /// The balance the account is currently stored under is only knowable from
    /// the stored account itself: a caller that computed a balance is not
    /// necessarily holding the one the key was built from.
    fn delete_staged_account_balance_sort_key(
        &self,
        pk: &PublicKey,
        token: &TokenAddress,
        state_hash: &StateHash,
    ) -> Result<()> {
        if let Some(bytes) = self.database.get_cf(
            self.staged_ledger_accounts_cf(),
            staged_account_key(state_hash, token, pk),
        )? {
            let stored: Account = serde_json::from_slice(&bytes)?;

            self.database.delete_cf(
                self.staged_ledger_account_balance_sort_cf(),
                staged_account_balance_sort_key(state_hash, token, stored.balance.0, pk),
            )?;
        }

        Ok(())
    }
}

fn is_genesis_prev_state_hash(state_hash: &StateHash) -> bool {
    state_hash.0 == MAINNET_GENESIS_PREV_STATE_HASH
        || state_hash.0 == HARDFORK_GENESIS_PREV_STATE_HASH
        || state_hash.0 == DEVNET_GENESIS_PREV_STATE_HASH
        || state_hash.0 == MAINNET_MESA_GENESIS_PREV_STATE_HASH
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ledger::diff::token::{TokenDiff, TokenDiffType},
        mina_blocks::v2::ZkappAccount,
    };
    use tempfile::TempDir;

    fn account(pk: &str, token: &TokenAddress, zkapp: bool) -> anyhow::Result<Account> {
        Ok(Account {
            public_key: PublicKey::new(pk)?,
            token: Some(token.clone()),
            zkapp: zkapp.then(ZkappAccount::default),
            ..Default::default()
        })
    }

    /// A fork genesis ledger holds custom token and zkApp accounts. The account
    /// counts must count each kind once, and the MINA counts only MINA
    /// accounts.
    #[test]
    fn genesis_ledger_counts_each_kind_of_account() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let store = IndexerStore::new(dir.path(), true)?;

        let mina = TokenAddress::default();
        let custom =
            TokenAddress::new("weihj2SSP7Z96acs56ygP64Te6wauzvWWfAPHKb1gzqem9J4Ne").unwrap();
        let pk0 = "B62qqmveaSLtpcfNeaF9KsEvLyjsoKvnfaHy4LHyApihPVzR3qDNNEG";
        let pk1 = "B62qjoDXHMPZx8AACUrdaKVyDcn7uxbym1kxodgMXztn6iJC2yqEKbs";

        // 2 MINA accounts (1 zkApp) + 2 custom token accounts (1 zkApp)
        let mut ledger = Ledger::new();
        ledger.insert_account(account(pk0, &mina, false)?, &mina);
        ledger.insert_account(account(pk1, &mina, true)?, &mina);
        ledger.insert_account(account(pk0, &custom, true)?, &custom);
        ledger.insert_account(account(pk1, &custom, false)?, &custom);

        let state_hash = StateHash::new(DEVNET_GENESIS_PREV_STATE_HASH)?;
        store.add_genesis_ledger(&state_hash, &ledger, 1, None)?;

        assert_eq!(store.get_num_accounts()?, Some(4));
        assert_eq!(store.get_num_mina_accounts()?, Some(2));
        assert_eq!(store.get_token_holders_num(&mina)?, Some(2));
        assert_eq!(store.get_num_zkapp_accounts()?, Some(2));
        assert_eq!(store.get_num_mina_zkapp_accounts()?, Some(1));

        // the recount agrees with the genesis counts
        assert!(!store.recount_best_ledger_accounts()?);

        // a store with the old wrong genesis counts is corrected
        store.set_num_mina_accounts(4)?;
        store.set_mina_token_holders_num(4)?;
        store.set_num_zkapp_accounts(0)?;
        assert!(store.recount_best_ledger_accounts()?);

        assert_eq!(store.get_num_accounts()?, Some(4));
        assert_eq!(store.get_num_mina_accounts()?, Some(2));
        // kept: the holder count is the next free holder index (see below)
        assert_eq!(store.get_token_holders_num(&mina)?, Some(4));
        assert_eq!(store.get_num_zkapp_accounts()?, Some(2));
        assert_eq!(store.get_num_mina_zkapp_accounts()?, Some(1));
        Ok(())
    }

    /// The MINA holder count is also the index the next new MINA token holder
    /// gets. The recount must not lower it below an index in use: the next
    /// holder would get that index too and overwrite the holder there, and
    /// every later diff of the overwritten holder fails.
    #[test]
    fn recount_keeps_the_mina_holder_indexes_in_use() -> anyhow::Result<()> {
        let dir = TempDir::new()?;
        let store = IndexerStore::new(dir.path(), true)?;

        let mina = TokenAddress::default();
        let pk0 = PublicKey::new("B62qqmveaSLtpcfNeaF9KsEvLyjsoKvnfaHy4LHyApihPVzR3qDNNEG")?;
        let pk1 = PublicKey::new("B62qjoDXHMPZx8AACUrdaKVyDcn7uxbym1kxodgMXztn6iJC2yqEKbs")?;

        let mut ledger = Ledger::new();
        ledger.insert_account(account(&pk0.0, &mina, false)?, &mina);
        ledger.insert_account(account(&pk1.0, &mina, false)?, &mina);
        let state_hash = StateHash::new(DEVNET_GENESIS_PREV_STATE_HASH)?;
        store.add_genesis_ledger(&state_hash, &ledger, 1, None)?;

        // applying a block sets the MINA token, without an owner
        store.set_token(&Token::mina_with_supply(1))?;

        let supply = |pk: &PublicKey| TokenDiff {
            public_key: pk.to_owned(),
            token: mina.to_owned(),
            diff: TokenDiffType::Supply(1),
        };

        // a MINA diff of an account the ledger counts gets a holder index
        // past the count of MINA accounts
        store.apply_token_diff(&state_hash, &supply(&pk0))?;
        let index0 = store.get_token_holder_index(&mina, &pk0)?.unwrap();
        assert!(index0 >= store.get_num_mina_accounts()?.unwrap());

        store.recount_best_ledger_accounts()?;

        // the next holder gets an index of its own
        store.apply_token_diff(&state_hash, &supply(&pk1))?;
        let index1 = store.get_token_holder_index(&mina, &pk1)?.unwrap();
        assert_ne!(index1, index0);

        // and both holders keep theirs
        store.apply_token_diff(&state_hash, &supply(&pk0))?;
        for (pk, index) in [(&pk0, index0), (&pk1, index1)] {
            let holder = store.get_token_holder(&mina, index)?.unwrap();
            assert_eq!(holder.public_key, *pk);
        }
        Ok(())
    }
}
