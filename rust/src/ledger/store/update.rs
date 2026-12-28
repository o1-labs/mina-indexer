//! Update account in ledger store

use crate::{
    base::{public_key::PublicKey, state_hash::StateHash},
    block::{post_hardfork::account_accessed::AccountAccessed, store::BlockStore},
    ledger::{
        account::Account,
        diff::{
            account::{zkapp::ZkappPaymentDiff, AccountDiff},
            token::TokenDiff,
        },
        token::{account::TokenAccount, Token, TokenAddress},
    },
    store::{
        zkapp::{
            actions::ZkappActionStore, events::ZkappEventStore, tokens::ZkappTokenStore,
            VerificationKeyChange, ZkappStore,
        },
        DbUpdate, IndexerStore, Result,
    },
};
use std::collections::HashSet;

#[derive(Debug, Clone)]
pub struct AccountUpdate {
    pub account_diffs: Vec<AccountDiff>,
    pub token_diffs: Vec<TokenDiff>,
    pub new_accounts: HashSet<(PublicKey, TokenAddress)>,
    pub new_zkapp_accounts: HashSet<(PublicKey, TokenAddress)>,

    /// The block's own account records -- authoritative for the fields no diff
    /// can derive. Empty for V1 blocks.
    pub accounts_accessed: Vec<AccountAccessed>,

    /// The block these diffs came from. Needed on unapply: the block-stated
    /// fields are not reversible from a diff, so they are restored from the
    /// parent block's staged account instead. Also the correct provenance for
    /// every per-diff write (events/actions/VK-history/staged accounts): a
    /// multi-block apply/unapply batch must attribute each update to *its own*
    /// block, not the best-tip target (mina-indexer#126).
    pub state_hash: StateHash,

    /// Height of `state_hash` -- paired with it for per-diff attribution.
    pub block_height: u32,
}

/// The block-stated account for `(pk, token)`, if this block touched it.
fn block_stated_account<'a>(
    accounts_accessed: &'a [AccountAccessed],
    pk: &PublicKey,
    token: &TokenAddress,
) -> Option<&'a Account> {
    accounts_accessed
        .iter()
        .map(|accessed| &accessed.account)
        .find(|account| {
            account.public_key == *pk
                && account.token.as_ref().unwrap_or(&TokenAddress::default()) == token
        })
}

/// Lay the block-stated fields over `account`. No ledger diff can derive them
/// -- `receipt_chain_hash` in particular is a Poseidon chain over the account's
/// transactions and the indexer has no hasher -- so they are only ever correct
/// if taken from the block that states them.
///
/// The zkApp account is here for a different reason: a diff only carries the
/// app-state fields it *changes*, and rebuilding the account from diffs starts
/// from an 8-wide default ([`ZKAPP_STATE_FIELD_ELEMENTS_NUM`]) that grows only
/// to the highest index a diff touches. On mesa, whose app state is 32 fields
/// wide, a zkApp that writes its first few fields ends up stored 8 wide, with
/// the remaining fields simply absent. The block states the account's zkApp in
/// full, at the protocol's width, so take it.
///
/// [`ZKAPP_STATE_FIELD_ELEMENTS_NUM`]: crate::constants::ZKAPP_STATE_FIELD_ELEMENTS_NUM
fn set_block_stated_fields(account: &mut Account, stated: Option<&Account>) {
    account.receipt_chain_hash = stated.and_then(|a| a.receipt_chain_hash.to_owned());
    account.voting_for = stated.and_then(|a| a.voting_for.to_owned());
    account.permissions = stated.and_then(|a| a.permissions.to_owned());

    // Set the zkApp account, but never *clear* it. An account cannot stop being a
    // zkApp on chain, and `stated` is the parent block's account on unapply --
    // which may be absent. Assigning `None` there would destroy the account's
    // zkApp and leave the store's zkApp-account counter one ahead of reality,
    // since the delete path only decrements it for an account it still sees as
    // a zkApp.
    if let Some(zkapp) = stated.and_then(|a| a.zkapp.as_ref()) {
        account.zkapp = Some(zkapp.to_owned());
    }
}

/// Roll an unapplied delegation back to the delegate the account had before
/// the block, which the parent block's account (`stated`) says. A delegation
/// diff holds only the new delegate, so [Account::delegation_unapply] can only
/// fall back to the account itself, which is wrong whenever the account had
/// delegated to another account before.
fn restore_delegate(account: &mut Account, diffs: &[AccountDiff], stated: Option<&Account>) {
    if let Some(stated) = stated {
        if diffs.iter().any(|diff| matches!(diff, AccountDiff::Delegation(_))) {
            account.delegate = stated.delegate.to_owned();
        }
    }
}

/// Roll the block-stated fields back for accounts the unapplied block merely
/// *accessed* -- ones it touched without producing any ledger diff for them.
fn unapply_accessed_only(
    db: &IndexerStore,
    accounts_accessed: &[AccountAccessed],
    diffed: &HashSet<(PublicKey, TokenAddress)>,
    parent_staged: &HashMap<(PublicKey, TokenAddress), Option<Account>>,
) -> Result<()> {
    for accessed in accounts_accessed.iter() {
        let pk = accessed.account.public_key.to_owned();
        let token = accessed.account.token.to_owned().unwrap_or_default();

        if diffed.contains(&(pk.clone(), token.clone())) {
            continue;
        }

        if let Some(mut account) = db.get_best_account(&pk, &token)? {
            let before_values = Some((account.is_zkapp_account(), account.balance.0));
            let stated = parent_staged
                .get(&(pk.clone(), token.clone()))
                .cloned()
                .flatten();

            set_block_stated_fields(&mut account, stated.as_ref());
            db.update_best_account(&pk, &token, before_values, Some(account), false)?;
        }
    }

    Ok(())
}

pub type DbAccountUpdate = DbUpdate<AccountUpdate>;

impl DbAccountUpdate {
    pub fn new(apply: Vec<AccountUpdate>, unapply: Vec<AccountUpdate>) -> Self {
        Self { apply, unapply }
    }

    pub fn apply_updates(
        db: &IndexerStore,
        apply: Vec<AccountUpdate>,
        best_state_hash: &StateHash,
    ) -> Result<()> {
        for AccountUpdate {
            account_diffs,
            token_diffs,
            new_accounts,
            accounts_accessed,
            state_hash,
            block_height,
            ..
        } in apply.into_iter()
        {
            // Every write in this update is attributed to the block it came from
            // -- its own `state_hash`/`block_height`, never the batch's best-tip.
            // A multi-block apply must not record one block's diffs under another,
            // else an event lands under a block that never held its command and
            // the events query fails (mina-indexer#126). `best_state_hash` is used
            // only for the batch-level supply update after the loop.
            let state_hash = &state_hash;
            let token_account_diffs = aggregate_token_account_diffs(account_diffs, false);
            let mut diffed: HashSet<(PublicKey, TokenAddress)> = HashSet::new();

            // apply account diffs
            for ((pk, token), diffs) in token_account_diffs {
                let before = db.get_best_account(&pk, &token)?;
                // VK hash on the account before this block's diffs, to detect an
                // actual VK change (vs a no-op re-set) at the hook below.
                let old_vk_hash = before
                    .as_ref()
                    .and_then(|a| a.zkapp.as_ref())
                    .map(|z| z.verification_key.hash.clone());
                let (before_values, mut after) = (
                    before.as_ref().map(|a| (a.is_zkapp_account(), a.balance.0)),
                    before.unwrap_or_else(|| {
                        Account::empty(
                            pk.clone(),
                            token.clone(),
                            diffs.iter().any(|diff| diff.creation_fee_paid()),
                        )
                    }),
                );

                for diff in diffs.iter() {
                    use AccountDiff::*;

                    after = match diff {
                        Payment(diff)
                        | FeeTransfer(diff)
                        | FeeTransferViaCoinbase(diff)
                        | ZkappPayment(ZkappPaymentDiff::Payment { payment: diff, .. }) => {
                            after.payment(diff)
                        }
                        Coinbase(diff) => after.coinbase(diff.amount),
                        Delegation(diff) => after.delegation(diff.delegate.clone(), diff.nonce),
                        FailedTransactionNonce(diff) => after.failed_transaction(diff.nonce),

                        // zkapp diffs
                        ZkappPayment(ZkappPaymentDiff::IncrementNonce(diff))
                        | ZkappIncrementNonce(diff) => after.zkapp_nonce(diff, state_hash),
                        ZkappFeePayerNonce(diff) => after.zkapp_fee_payer_nonce(diff, state_hash),
                        ZkappState(diff) => {
                            let after = after.zkapp_state(diff, state_hash);
                            db.add_zkapp_state(
                                &diff.token,
                                &diff.public_key,
                                &after.zkapp.as_ref().expect("zkapp").app_state,
                            )?;
                            after
                        }
                        ZkappPermissions(diff) => {
                            db.add_zkapp_permissions(
                                &diff.token,
                                &diff.public_key,
                                &diff.permissions,
                            )?;
                            after.zkapp_permissions(diff, state_hash)
                        }
                        ZkappVerificationKey(diff) => {
                            db.add_zkapp_verification_key(
                                &diff.token,
                                &diff.public_key,
                                &diff.verification_key,
                            )?;
                            // record an actual VK change (skip no-op re-sets to
                            // the same hash) in the height-ordered history index
                            if old_vk_hash.as_ref() != Some(&diff.verification_key.hash) {
                                db.add_zkapp_verification_key_change(
                                    &diff.public_key,
                                    block_height,
                                    state_hash,
                                    &VerificationKeyChange {
                                        token: diff.token.clone(),
                                        txn_hash: diff.txn_hash.clone(),
                                        old_vk_hash: old_vk_hash.clone(),
                                        verification_key: diff.verification_key.clone(),
                                    },
                                )?;
                            }
                            after.zkapp_verification_key(diff, state_hash)
                        }
                        ZkappUri(diff) => {
                            db.add_zkapp_uri(&diff.token, &diff.public_key, &diff.zkapp_uri)?;
                            after.zkapp_uri(diff, state_hash)
                        }
                        ZkappTokenSymbol(diff) => {
                            db.add_zkapp_token_symbol(
                                &diff.token,
                                &diff.public_key,
                                &diff.token_symbol,
                            )?;
                            after.zkapp_token_symbol(diff, state_hash)
                        }
                        ZkappTiming(diff) => {
                            db.add_zkapp_timing(&diff.token, &diff.public_key, &diff.timing)?;
                            after.zkapp_timing(diff, state_hash)
                        }
                        ZkappVotingFor(diff) => after.zkapp_voting_for(diff, state_hash),
                        ZkappProvedState(diff) => after.zkapp_proved_state(diff, state_hash),

                        // these diffs do not modify the account
                        ZkappActions(diff) => {
                            db.add_actions(
                                &diff.public_key,
                                &diff.token,
                                &diff.actions,
                                state_hash,
                                block_height,
                                &diff.txn_hash,
                            )?;

                            after
                        }
                        ZkappEvents(diff) => {
                            db.add_events(
                                &diff.public_key,
                                &diff.token,
                                &diff.events,
                                state_hash,
                                block_height,
                                &diff.txn_hash,
                            )?;

                            after
                        }
                        // zkapp account diffs should be expanded
                        Zkapp(_) => unreachable!(),
                    };
                }

                // Take the block-stated fields from the block. Without this they keep
                // whatever the genesis ledger said, forever.
                if let Some(stated) = block_stated_account(&accounts_accessed, &pk, &token) {
                    set_block_stated_fields(&mut after, Some(stated));
                }

                // update staged ledger account
                db.set_staged_account(&pk, &token, state_hash, block_height, &after)?;

                db.update_best_account(
                    &pk,
                    &token,
                    before_values,
                    Some(after),
                    new_accounts.contains(&(pk.clone(), token.clone())),
                )?;

                diffed.insert((pk, token));
            }

            // A block can *access* an account without producing any ledger diff for it,
            // and it still states that account's fields. Lay those over too, or the store
            // drifts from the ledger (which applies every accessed record).
            for accessed in accounts_accessed.iter() {
                let stated = &accessed.account;
                let pk = stated.public_key.to_owned();
                let token = stated.token.to_owned().unwrap_or_default();

                if diffed.contains(&(pk.clone(), token.clone())) {
                    continue;
                }

                if let Some(mut account) = db.get_best_account(&pk, &token)? {
                    let before_values = Some((account.is_zkapp_account(), account.balance.0));

                    set_block_stated_fields(&mut account, Some(stated));

                    db.set_staged_account(&pk, &token, state_hash, block_height, &account)?;
                    db.update_best_account(&pk, &token, before_values, Some(account), false)?;
                }
            }

            // apply token diffs
            for diffs in aggregate_token_diffs(token_diffs).values() {
                if !diffs.is_empty() {
                    db.apply_best_token_diffs(state_hash, diffs)?;
                }
            }
        }

        // batch-level: MINA supply after the whole apply is the best tip's
        if let Some(supply) = db.get_block_total_currency(best_state_hash)? {
            db.set_token(&Token::mina_with_supply(supply))?;
        }

        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    pub fn unapply_updates(
        db: &IndexerStore,
        unapply: Vec<AccountUpdate>,
        best_state_hash: &StateHash,
    ) -> Result<()> {
        // unapply account & token diffs, remove accounts
        for AccountUpdate {
            account_diffs,
            token_diffs,
            new_accounts,
            accounts_accessed,
            state_hash: unapplied_state_hash,
            block_height,
            ..
        } in unapply
        {
            let token_account_diffs = aggregate_token_account_diffs(account_diffs, true);
            let mut diffed: HashSet<(PublicKey, TokenAddress)> = HashSet::new();

            // The block-stated fields (receipt_chain_hash, voting_for, permissions) are
            // laid over the account on apply and cannot be reversed from a diff. Restore
            // them from the parent block's staged account -- the state before this block.
            let parent = db.get_block_parent_hash(&unapplied_state_hash)?;

            // the parent's staged accounts of every account rolled back here, in one
            // walk: walking per account re-read each block diff once per account
            let rolled_back: HashSet<(PublicKey, TokenAddress)> = token_account_diffs
                .keys()
                .cloned()
                .chain(accounts_accessed.iter().map(|accessed| {
                    (
                        accessed.account.public_key.to_owned(),
                        accessed.account.token.to_owned().unwrap_or_default(),
                    )
                }))
                .collect();
            let parent_staged = parent
                .as_ref()
                .and_then(|parent| db.get_staged_accounts(&rolled_back, parent).ok())
                .unwrap_or_default();

            for ((pk, token), diffs) in token_account_diffs {
                let before = db.get_best_account(&pk, &token)?;
                let (before_values, mut after) = (
                    before.as_ref().map(|a| (a.is_zkapp_account(), a.balance.0)),
                    before.expect("account to unapply"),
                );

                for diff in diffs.iter() {
                    use AccountDiff::*;

                    after = match diff {
                        Payment(diff)
                        | FeeTransfer(diff)
                        | FeeTransferViaCoinbase(diff)
                        | ZkappPayment(ZkappPaymentDiff::Payment { payment: diff, .. }) => {
                            after.payment_unapply(diff)
                        }
                        Coinbase(diff) => after.coinbase_unapply(diff),
                        Delegation(diff) => {
                            db.remove_pk_delegate(pk.clone())?;
                            after.delegation_unapply(diff)
                        }
                        FailedTransactionNonce(diff) => after.failed_transaction_unapply(diff),

                        // zkapp diffs
                        ZkappPayment(ZkappPaymentDiff::IncrementNonce(_))
                        | ZkappIncrementNonce(_) => after.zkapp_nonce_unapply(),
                        ZkappFeePayerNonce(diff) => after.zkapp_fee_payer_nonce_unapply(diff),
                        ZkappState(diff) => {
                            let zkapp_state = db
                                .remove_last_zkapp_state(&diff.token, &diff.public_key)
                                .ok();

                            if let Some(app_state) = zkapp_state {
                                let mut zkapp = after.zkapp.expect("zkapp");
                                zkapp.app_state = app_state;

                                Account {
                                    zkapp: Some(zkapp),
                                    ..after
                                }
                            } else {
                                Account {
                                    zkapp: None,
                                    ..after
                                }
                            }
                        }
                        ZkappPermissions(diff) => {
                            let permissions = db
                                .remove_last_zkapp_permissions(&diff.token, &diff.public_key)
                                .ok();

                            Account {
                                permissions,
                                ..after
                            }
                        }
                        ZkappVerificationKey(diff) => {
                            // roll back the history record for this change (no-op
                            // when none was written, i.e. the apply saw no change)
                            db.remove_zkapp_verification_key_change(
                                &diff.public_key,
                                block_height,
                                &unapplied_state_hash,
                            )
                            .ok();

                            let vk = db
                                .remove_last_zkapp_verification_key(&diff.token, &diff.public_key)
                                .ok();

                            if let Some(vk) = vk {
                                let mut zkapp = after.zkapp.expect("zkapp");
                                zkapp.verification_key = vk;

                                Account {
                                    zkapp: Some(zkapp),
                                    ..after
                                }
                            } else {
                                Account {
                                    zkapp: None,
                                    ..after
                                }
                            }
                        }
                        ZkappUri(diff) => {
                            let zkapp_uri =
                                db.remove_last_zkapp_uri(&diff.token, &diff.public_key).ok();

                            if let Some(zkapp_uri) = zkapp_uri {
                                let mut zkapp = after.zkapp.expect("zkapp");
                                zkapp.zkapp_uri = zkapp_uri;

                                Account {
                                    zkapp: Some(zkapp),
                                    ..after
                                }
                            } else {
                                Account {
                                    zkapp: None,
                                    ..after
                                }
                            }
                        }
                        ZkappTokenSymbol(diff) => {
                            let token_symbol = db
                                .remove_last_zkapp_token_symbol(&diff.token, &diff.public_key)
                                .ok();

                            Account {
                                token_symbol,
                                ..after
                            }
                        }
                        ZkappTiming(diff) => {
                            let timing = db
                                .remove_last_zkapp_timing(&diff.token, &diff.public_key)
                                .ok();

                            Account { timing, ..after }
                        }
                        ZkappActions(diff) => {
                            db.remove_actions(&pk, &token, diff.actions.len() as u32)?;
                            after
                        }
                        ZkappEvents(diff) => {
                            db.remove_events(&pk, &token, diff.events.len() as u32)?;
                            after
                        }
                        ZkappProvedState(_) | ZkappVotingFor(_) => after,

                        // zkapp diffs should be expanded by this point
                        Zkapp(_) => unreachable!(),
                    };
                }

                // Roll the block-stated fields back to what the parent block said. A diff
                // cannot reverse them, so without this the account keeps the *unapplied*
                // (orphaned) block's values.
                let stated = parent_staged
                    .get(&(pk.clone(), token.clone()))
                    .cloned()
                    .flatten();
                let stated_before = stated.as_ref();

                after.receipt_chain_hash =
                    stated_before.and_then(|a| a.receipt_chain_hash.to_owned());
                after.voting_for = stated_before.and_then(|a| a.voting_for.to_owned());
                after.permissions = stated_before.and_then(|a| a.permissions.to_owned());

                // roll the block-stated fields back to what the parent block said
                set_block_stated_fields(&mut after, stated_before);
                restore_delegate(&mut after, &diffs, stated_before);

                if new_accounts.contains(&(pk.clone(), token.clone())) {
                    // Remove the staged account of the block being unapplied (the
                    // orphan), not the new best tip -- `state_hash` is the block staying
                    // canonical.
                    db.remove_staged_account(&pk, &token, &unapplied_state_hash, block_height)?;
                }

                db.update_best_account(&pk, &token, before_values, Some(after), false)?;

                diffed.insert((pk, token));
            }

            // ...and the same for accounts the orphaned block merely *accessed*
            unapply_accessed_only(db, &accounts_accessed, &diffed, &parent_staged)?;

            // unapply token diffs
            for diffs in aggregate_token_diffs(token_diffs).values() {
                if !diffs.is_empty() {
                    db.unapply_best_token_diffs(diffs)?;
                }
            }

            // Remove accounts the unapplied (orphaned) block created -- but only when the
            // new best chain does not also create them. A public key can be created by
            // several blocks at the same height (its own fork plus the canonical one); as
            // the tip wobbles across forks, a late unapply of one fork must not delete an
            // account the canonical chain already created and credited. Deleting
            // unconditionally wiped live accounts and made the ledger depend on block
            // arrival order.
            let created: HashSet<(PublicKey, TokenAddress)> =
                new_accounts.iter().cloned().collect();
            let best_staged = db
                .get_staged_accounts(&created, best_state_hash)
                .unwrap_or_default();
            for (pk, token) in new_accounts.iter() {
                let on_best_chain = best_staged
                    .get(&(pk.clone(), token.clone()))
                    .is_some_and(Option::is_some);

                if !on_best_chain {
                    db.update_best_account(pk, token, None, None, false)?;
                }
            }

            // batch-level: MINA supply after the whole unapply is the best tip's
            if let Some(supply) = db.get_block_total_currency(best_state_hash)? {
                db.set_token(&Token::mina_with_supply(supply))?;
            }
        }

        Ok(())
    }
}

use super::{best::BestLedgerStore, staged::StagedLedgerStore};
use std::collections::HashMap;

/// Aggregate diffs per token account.
///
/// `debits_first` sets the intra-account fold order. These diffs are not in the
/// order the protocol applied them and an unsigned balance saturates at zero,
/// so the order matters and is opposite for apply vs unapply:
/// - **apply** adds credits before subtracting debits (`debits_first = false`),
///   or a debit that a same-block payment funds underflows to zero (see PR
///   #85).
/// - **unapply** is the exact inverse: it folds the apply order backwards, so
///   it reverses the debits (adding them back) before reversing the credits
///   (subtracting them) (`debits_first = true`). Subtracting a large credit
///   first saturates at zero and permanently loses the balance above it -- the
///   bug behind issue #86. Backwards also undoes the nonce writes last to
///   first, which leaves the nonce the account had before the block.
///
/// See [AccountDiff::applies_after_credits].
fn aggregate_token_account_diffs(
    account_diffs: Vec<AccountDiff>,
    debits_first: bool,
) -> HashMap<(PublicKey, TokenAddress), Vec<AccountDiff>> {
    let mut token_account_diffs = <HashMap<(_, _), Vec<_>>>::with_capacity(account_diffs.len());

    for diff in account_diffs {
        let pk = diff.public_key();
        let token = diff.token();

        if let Some(mut diffs) = token_account_diffs.remove(&(pk.to_owned(), token.to_owned())) {
            diffs.push(diff);
            token_account_diffs.insert((pk, token), diffs);
        } else {
            token_account_diffs.insert((pk, token), vec![diff]);
        }
    }

    // Stable sort keeps the block order within both groups. Unapply undoes the
    // apply order backwards, so the nonce writes are undone last to first.
    for diffs in token_account_diffs.values_mut() {
        diffs.sort_by_key(AccountDiff::applies_after_credits);

        if debits_first {
            diffs.reverse();
        }
    }

    token_account_diffs
}

/// Aggregate token diffs per token
fn aggregate_token_diffs(token_diffs: Vec<TokenDiff>) -> HashMap<TokenAddress, Vec<TokenDiff>> {
    let mut acc = <HashMap<TokenAddress, Vec<TokenDiff>>>::with_capacity(token_diffs.len());

    for diff in token_diffs {
        let token = diff.token.to_owned();

        if let Some(mut diffs) = acc.remove(&token) {
            diffs.push(diff);
            acc.insert(token, diffs);
        } else {
            acc.insert(token, vec![diff]);
        }
    }

    acc
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        base::{amount::Amount, nonce::Nonce},
        command::TxnHash,
        ledger::diff::account::{DelegationDiff, PaymentDiff, UpdateType},
    };

    fn pk() -> PublicKey {
        "B62qrVDERNv1cj1KiPe82ErRkbcS6Cc3sUobVU6KdfbMeXQFyHPGUq8".into()
    }

    fn mina_payment(update_type: UpdateType, amount: u64) -> AccountDiff {
        AccountDiff::Payment(PaymentDiff {
            amount: Amount(amount),
            update_type,
            public_key: pk(),
            token: None,
            txn_hash: None,
        })
    }

    /// Regression for issue #86.
    ///
    /// An account's diffs are folded into an unsigned balance that saturates at
    /// zero, so the fold order must be opposite for apply and unapply. Apply
    /// adds the credit before subtracting the debits; unapply is the exact
    /// inverse and must add the debits back before subtracting the credit.
    /// Sharing apply's credits-first order on unapply subtracted a large
    /// credit first, underflowed to zero, and permanently lost the balance
    /// above it (the +61.1 MINA bug).
    #[test]
    fn unapply_orders_debits_before_credits() {
        // the 531095 shape: one large incoming credit and two smaller debits
        let diffs = vec![
            mina_payment(UpdateType::Debit(None), 1_000_000_000),
            mina_payment(UpdateType::Credit, 5_000_000_000_000),
            mina_payment(UpdateType::Debit(None), 100_000_000_000),
        ];
        let key = (pk(), TokenAddress::default());

        // apply: credits first, so a same-block payment funds its debits
        let apply = aggregate_token_account_diffs(diffs.clone(), false);
        let ordered = &apply[&key];
        assert!(
            !ordered.first().unwrap().is_debit(),
            "apply must fold the credit first"
        );
        assert!(
            ordered.last().unwrap().is_debit(),
            "apply must fold the debits last"
        );

        // unapply: debits first, so reversing the credit (a subtraction) never
        // underflows past the debits it is paired with
        let unapply = aggregate_token_account_diffs(diffs, true);
        let ordered = &unapply[&key];
        assert!(
            ordered.first().unwrap().is_debit(),
            "unapply must fold the debits first"
        );
        assert!(
            !ordered.last().unwrap().is_debit(),
            "unapply must fold the credit last"
        );
    }

    /// The invariant the ordering above exists to protect (issue #86),
    /// exercised on real balances: **apply then unapply restores the
    /// starting balance exactly** -- and it only does so because unapply
    /// folds debits first. The balance is unsigned and saturates at zero
    /// (`Account::debit`), so unapplying a large credit *before* adding its
    /// paired debits back underflows and permanently inflates the balance.
    /// This asserts the round-trip identity AND that the fold order is
    /// load-bearing (the credits-first unapply yields the wrong, +MINA
    /// answer).
    #[test]
    fn apply_then_unapply_restores_balance() {
        let key = (pk(), TokenAddress::default());
        // #86 shape: a large incoming credit fully spent by two debits, on an
        // account that starts -- and must end -- at zero.
        let diffs = vec![
            mina_payment(UpdateType::Credit, 100_000_000_000),
            mina_payment(UpdateType::Debit(None), 30_000_000_000),
            mina_payment(UpdateType::Debit(None), 30_000_000_000),
        ];

        let fold = |start: &Account, order: &[AccountDiff], unapply: bool| {
            let mut acct = start.clone();
            for d in order {
                if let AccountDiff::Payment(p) = d {
                    acct = if unapply {
                        acct.payment_unapply(p)
                    } else {
                        acct.payment(p)
                    };
                }
            }
            acct.balance.0
        };

        let start = Account::empty(pk(), TokenAddress::default(), false);
        assert_eq!(start.balance.0, 0);

        // apply (credits first): 0 + 100 - 30 - 30 = 40
        let apply = aggregate_token_account_diffs(diffs.clone(), false);
        let applied = Account {
            balance: Amount(fold(&start, &apply[&key], false)),
            ..start.clone()
        };
        assert_eq!(applied.balance.0, 40_000_000_000, "apply: 0 +100 -30 -30");

        // unapply (correct: debits first) restores exactly zero: 40 +30 +30 -100
        let unapply = aggregate_token_account_diffs(diffs.clone(), true);
        assert_eq!(
            fold(&applied, &unapply[&key], true),
            0,
            "apply then unapply must restore the starting balance"
        );

        // unapply in the WRONG (credits-first) order: 40 -100 saturates to 0,
        // then +30 +30 = 60 -- the exact #86 over-count. Guards the order.
        let wrong = aggregate_token_account_diffs(diffs, false);
        assert_eq!(
            fold(&applied, &wrong[&key], true),
            60_000_000_000,
            "credits-first unapply underflows and inflates the balance"
        );
    }

    /// Unapplying a delegation restores the delegate the account had before
    /// the block, not the account itself
    #[test]
    fn unapply_delegation_restores_the_previous_delegate() {
        let previous = PublicKey::from("B62qn4SxXSBZuCUCKH3ZqgP32eab9bKNrEXkjoczEnerihQrSNnxoc5");
        let next = PublicKey::from("B62qiW9Qwv9UnKfNKdBm6hRLNDobv46rVhX1trGdB35YCNT33CSCVt5");

        // the account as the parent block states it: delegating to `previous`
        let before = Account {
            delegate: previous.into(),
            nonce: Some(Nonce(4)),
            ..Account::empty(pk(), TokenAddress::default(), false)
        };
        let diff = DelegationDiff {
            delegator: pk(),
            delegate: next,
            nonce: Some(Nonce(5)),
            txn_hash: TxnHash::default(),
        };
        let diffs = [AccountDiff::Delegation(diff.clone())];

        let applied = before.clone().delegation(diff.delegate.clone(), diff.nonce);
        let mut undone = applied.delegation_unapply(&diff);
        restore_delegate(&mut undone, &diffs, Some(&before));
        assert_eq!(undone, before);

        // without the parent's account there is nothing to restore from
        let mut unknown = before.clone().delegation(diff.delegate.clone(), diff.nonce);
        unknown = unknown.delegation_unapply(&diff);
        let guessed = unknown.clone();
        restore_delegate(&mut unknown, &diffs, None);
        assert_eq!(unknown, guessed);

        // and an account the block did not delegate for keeps its delegate
        let mut paid = before.clone();
        restore_delegate(
            &mut paid,
            &[mina_payment(UpdateType::Credit, 1)],
            Some(&Account::empty(pk(), TokenAddress::default(), false)),
        );
        assert_eq!(paid, before);
    }

    /// Devnet block 582761. One account sends a payment (nonce 0), then pays
    /// the fee of two zkApp commands (nonces 1 and 2). The block states the
    /// account's nonce as 3 after it.
    fn block_582761() -> (PublicKey, Vec<AccountDiff>, StateHash) {
        use crate::{
            block::precomputed::{CurrencyEncoding, PcbVersion, PrecomputedBlock},
            ledger::diff::LedgerDiff,
        };

        let path = std::path::PathBuf::from(
            "./tests/data/devnet/devnet-582761-3NKxDDJ1k3nEH1anCESjpqsesQpAkRboTDPkWnYhLkRFVuDt4S52.json",
        );
        let block =
            PrecomputedBlock::parse_file(&path, PcbVersion::V2(CurrencyEncoding::DecimalMina))
                .expect("block 582761");
        let diff = LedgerDiff::from_precomputed(&block);

        (
            "B62qqmr8FEH2vARR3xF7zhtnnP8Qk89r7a6Df1tzg2Ujqxaw6XJrRSx".into(),
            diff.account_diffs.into_iter().flatten().collect(),
            diff.state_hash,
        )
    }

    /// The nonce and balance part of the per-diff unapply in [unapply_updates]
    fn unapply_diff(account: Account, diff: &AccountDiff) -> Account {
        use AccountDiff::*;

        match diff {
            Payment(diff)
            | FeeTransfer(diff)
            | FeeTransferViaCoinbase(diff)
            | ZkappPayment(ZkappPaymentDiff::Payment { payment: diff, .. }) => {
                account.payment_unapply(diff)
            }
            Delegation(diff) => account.delegation_unapply(diff),
            FailedTransactionNonce(diff) => account.failed_transaction_unapply(diff),
            ZkappPayment(ZkappPaymentDiff::IncrementNonce(_)) | ZkappIncrementNonce(_) => {
                account.zkapp_nonce_unapply()
            }
            ZkappFeePayerNonce(diff) => account.zkapp_fee_payer_nonce_unapply(diff),
            _ => account,
        }
    }

    /// An account's nonce writes are applied in block order, even when a
    /// payment's debit sets the nonce and later zkApp fee payer updates set it
    /// again. Credits-first moved the payment after them and put the nonce
    /// back to 1.
    #[test]
    fn apply_keeps_the_block_order_of_nonce_writes() {
        let (fee_payer, diffs, state_hash) = block_582761();
        let key = (fee_payer.clone(), TokenAddress::default());
        let before = Account {
            nonce: Some(Nonce(0)),
            balance: Amount(100_000_000_000),
            ..Account::empty(fee_payer, TokenAddress::default(), false)
        };

        let applied = aggregate_token_account_diffs(diffs, false)[&key]
            .iter()
            .fold(before, |account, diff| {
                account.apply_account_diff(diff, &state_hash)
            });

        assert_eq!(applied.nonce, Some(Nonce(3)), "the block states nonce 3");
    }

    /// Unapply undoes the nonce writes in reverse block order, so the account
    /// gets back the nonce it had before the block
    #[test]
    fn unapply_reverses_the_block_order_of_nonce_writes() {
        let (fee_payer, diffs, _) = block_582761();
        let key = (fee_payer.clone(), TokenAddress::default());
        let applied = Account {
            nonce: Some(Nonce(3)),
            balance: Amount(100_000_000_000),
            ..Account::empty(fee_payer, TokenAddress::default(), false)
        };

        let unapplied = aggregate_token_account_diffs(diffs, true)[&key]
            .iter()
            .fold(applied, unapply_diff);

        assert_eq!(
            unapplied.nonce,
            Some(Nonce(0)),
            "the nonce before the block"
        );
    }
}
