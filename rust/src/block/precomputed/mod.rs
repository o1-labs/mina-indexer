//! Indexer internal precomputed block representation

pub(crate) mod v1;
pub(crate) mod v2;

use super::{
    epoch_data::EpochSeed,
    extract_network_height_hash,
    post_hardfork::{
        account_accessed::AccountAccessed, account_created::AccountCreated, token_used::TokenUsed,
    },
    Block, StateHash, VrfOutput,
};
use crate::{
    base::{amount::Amount, blockchain_length::BlockchainLength, public_key::PublicKey},
    canonicity::Canonicity,
    chain::Network,
    command::{signed::TxnHash, UserCommandWithStatus, UserCommandWithStatusT},
    constants::*,
    ledger::{
        coinbase::{Coinbase, CoinbaseFeeTransfer, CoinbaseKind},
        token::TokenAddress,
        LedgerHash,
    },
    protocol::serialization_types::staged_ledger_diff as mina_rs,
    snark_work::SnarkWorkSummary,
    store::username::UsernameUpdate,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
};
use v1::{BlockFileV1, PrecomputedBlockV1, PrecomputedBlockWithCanonicityV1};
use v2::{BlockFileDataV2, BlockFileV2, PrecomputedBlockV2, PrecomputedBlockWithCanonicityV2};

pub struct BlockFileContents {
    pub(crate) network: Network,
    pub(crate) state_hash: StateHash,
    pub(crate) blockchain_length: BlockchainLength,
    pub(crate) contents: Vec<u8>,
}

/// How a block's producer wrote currency amounts.
///
/// The two V2 networks disagree, and nothing in the block says which is which --
/// both declare `protocol_version` transaction 3. Only the network does, so this
/// rides on [PcbVersion] and is decided once, at the genesis-hash dispatch.
///
/// The hardfork mainnet node writes `balance_change.magnitude` as an integer
/// count of nanomina (`"2000000000"` is 2 MINA). The newer devnet/mesa node
/// writes it as decimal MINA (`"120"` is 120 MINA, `"2.2"` is 2.2 MINA). The
/// shapes overlap: `"150"` is 150 nanomina on one and 150 MINA on the other, a
/// factor of a billion apart, so no amount of looking at the text can tell them
/// apart.
#[derive(Default, Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum CurrencyEncoding {
    /// Integer nanomina, as the hardfork mainnet node writes them.
    #[default]
    Nanomina,

    /// Decimal MINA, as the devnet and mesa mainnet node writes them.
    DecimalMina,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub enum PcbVersion {
    #[default]
    V1,
    V2(CurrencyEncoding),
}

impl PcbVersion {
    /// The version of a block at `blockchain_length` on `network`.
    ///
    /// Height says whether the block is post-hardfork; only the network says
    /// how its producer writes currency.
    pub fn for_block(network: &Network, blockchain_length: BlockchainLength) -> Self {
        if blockchain_length.is_hardfork() {
            Self::V2(CurrencyEncoding::for_network(network))
        } else {
            Self::V1
        }
    }
}

impl CurrencyEncoding {
    /// The encoding `network`'s block producer writes.
    ///
    /// Only devnet runs the newer node. Everything else keeps the
    /// nanomina reading, which is what the indexer has always done for integer
    /// magnitudes -- an unrecognized network is not silently reinterpreted.
    pub fn for_network(network: &Network) -> Self {
        match network {
            Network::Devnet => Self::DecimalMina,
            _ => Self::Nanomina,
        }
    }

    /// The encoding of a block on `network` whose chain has `genesis_state_hash`.
    ///
    /// mainnet runs the newer node only since its mesa fork, so its chains
    /// differ: the mesa chain writes decimal MINA, the Berkeley chain nanomina.
    pub fn for_chain(network: &Network, genesis_state_hash: &StateHash) -> Self {
        if genesis_state_hash.0 == MAINNET_MESA_GENESIS_HASH {
            Self::DecimalMina
        } else {
            Self::for_network(network)
        }
    }

    /// Rewrite every currency magnitude in a block's JSON to canonical
    /// nanomina, so that past this point nothing in the indexer has to know how
    /// the producer wrote it.
    ///
    /// This runs on the file being ingested and nowhere else. Blocks in the
    /// store are already canonical -- they are re-read straight through
    /// `Deserialize`, which never scales -- so a stored block cannot be scaled
    /// a second time.
    fn normalize_block_json(&self, json: &mut serde_json::Value) {
        if let Self::Nanomina = self {
            return;
        }

        match json {
            serde_json::Value::Object(map) => {
                // a supply adjustment is the pair {"magnitude": _, "sgn": _}
                if map.contains_key("sgn") {
                    if let Some(magnitude) = map.get_mut("magnitude") {
                        if let Some(canonical) = Self::mina_text_to_nanomina(magnitude) {
                            *magnitude = serde_json::Value::String(canonical);
                        }
                    }
                }

                for value in map.values_mut() {
                    self.normalize_block_json(value);
                }
            }
            serde_json::Value::Array(values) => {
                for value in values.iter_mut() {
                    self.normalize_block_json(value);
                }
            }
            _ => (),
        }
    }

    /// Scale a decimal MINA magnitude to nanomina, preserving its string shape.
    /// Returns `None` for anything unparseable, leaving the value for the
    /// deserializer to reject with its own error.
    fn mina_text_to_nanomina(magnitude: &serde_json::Value) -> Option<String> {
        use rust_decimal::{prelude::ToPrimitive, Decimal};

        let mina = magnitude.as_str()?.parse::<Decimal>().ok()?;
        let nanomina = (mina * crate::constants::MINA_SCALE_DEC).round().to_u64()?;

        Some(nanomina.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum PrecomputedBlock {
    V1(Box<PrecomputedBlockV1>),
    V2(Box<PrecomputedBlockV2>),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum PrecomputedBlockWithCanonicity {
    V1(Box<PrecomputedBlockWithCanonicityV1>),
    V2(Box<PrecomputedBlockWithCanonicityV2>),
}

impl PrecomputedBlock {
    pub fn from_file_contents(
        block_file_contents: BlockFileContents,
        version: PcbVersion,
    ) -> anyhow::Result<Self> {
        let state_hash = block_file_contents.state_hash;
        let blockchain_length = block_file_contents.blockchain_length;

        // Precomputed blocks are not always valid UTF-8: `sok_digest` holds raw
        // bytes, and a token symbol or a zkApp URI can be any bytes. Strict
        // decoding rejects those blocks, and a lossy decode changes the bytes
        // that the zkApp hash needs, so keep them.
        let contents = crate::utility::raw_text::decode(&block_file_contents.contents);

        match version {
            PcbVersion::V1 => {
                let BlockFileV1 {
                    scheduled_time,
                    protocol_state,
                    staged_ledger_diff,
                } = serde_json::from_str(&contents)?;
                Ok(Self::V1(Box::new(PrecomputedBlockV1 {
                    state_hash,
                    scheduled_time,
                    blockchain_length,
                    network: block_file_contents.network,
                    protocol_state: protocol_state.into(),
                    staged_ledger_diff: staged_ledger_diff.into(),
                })))
            }
            PcbVersion::V2(encoding) => {
                // Currency text is in the producer's encoding, and this is the
                // only place that knows which one. Convert it here so the rest
                // of the indexer only ever sees nanomina.
                let block_file: BlockFileV2 = match encoding {
                    CurrencyEncoding::Nanomina => serde_json::from_str(&contents)?,
                    CurrencyEncoding::DecimalMina => {
                        let mut json: serde_json::Value = serde_json::from_str(&contents)?;
                        encoding.normalize_block_json(&mut json);

                        serde_json::from_value(json)?
                    }
                };

                let BlockFileV2 {
                    version: _,
                    data:
                        BlockFileDataV2 {
                            scheduled_time,
                            protocol_state,
                            staged_ledger_diff,
                            tokens_used,
                            accounts_accessed,
                            accounts_created,
                        },
                } = block_file;
                Ok(Self::V2(Box::new(PrecomputedBlockV2 {
                    state_hash,
                    scheduled_time,
                    blockchain_length,
                    network: block_file_contents.network,
                    protocol_state,
                    staged_ledger_diff,
                    tokens_used,
                    accounts_accessed,
                    accounts_created,
                })))
            }
        }
    }

    pub fn new(
        network: Network,
        blockchain_length: BlockchainLength,
        state_hash: StateHash,
        contents: Vec<u8>,
        version: PcbVersion,
    ) -> anyhow::Result<Self> {
        Self::from_file_contents(
            BlockFileContents {
                contents,
                network,
                state_hash,
                blockchain_length,
            },
            version,
        )
    }

    /// Parses the precomputed block if the path is a valid block file and
    /// automatically determines the version.
    pub fn from_path(path: &Path) -> anyhow::Result<Self> {
        let (network, blockchain_length, state_hash) = extract_network_height_hash(path);
        let version = PcbVersion::for_block(&network, blockchain_length);
        let contents = std::fs::read(path)?;

        Self::new(network, blockchain_length, state_hash, contents, version)
    }

    /// Parses the precomputed block if the path is a valid block file
    pub fn parse_file(path: &Path, version: PcbVersion) -> anyhow::Result<Self> {
        let (network, blockchain_length, state_hash) = extract_network_height_hash(path);
        let contents = std::fs::read(path)?;

        Self::new(network, blockchain_length, state_hash, contents, version)
    }

    pub fn scheduled_time(&self) -> String {
        match self {
            Self::V1(v1) => v1.scheduled_time.to_string(),
            Self::V2(v2) => v2.scheduled_time.to_string(),
        }
    }

    pub fn previous_state_hash(&self) -> StateHash {
        match self {
            Self::V1(v1) => {
                StateHash::from_hashv1(v1.protocol_state.previous_state_hash.to_owned())
            }
            Self::V2(v2) => v2.protocol_state.previous_state_hash.to_owned(),
        }
    }

    pub fn accounts_accessed(&self) -> Vec<AccountAccessed> {
        match self {
            Self::V1(_v1) => vec![],
            Self::V2(v2) => v2
                .accounts_accessed
                .iter()
                .cloned()
                .map(AccountAccessed::from)
                .collect(),
        }
    }

    pub fn accounts_created_v2(&self) -> Vec<AccountCreated> {
        match self {
            Self::V1(_v1) => vec![],
            Self::V2(v2) => v2
                .accounts_created
                .iter()
                .cloned()
                .map(AccountCreated::from)
                .collect(),
        }
    }

    pub fn tokens_used(&self) -> HashMap<TokenAddress, (PublicKey, TokenAddress)> {
        match self {
            Self::V1(_v1) => HashMap::new(),
            Self::V2(v2) => {
                let mut used = HashMap::new();

                v2.tokens_used
                    .iter()
                    .cloned()
                    .map(TokenUsed::from)
                    .for_each(|tu| {
                        if let (Some(pk), Some(t)) = (tu.token_owner, tu.payment_token) {
                            used.insert(tu.used_token, (pk, t));
                        }
                    });

                used
            }
        }
    }

    ////////////////////////
    // Staged ledger diff //
    ////////////////////////

    /// User commands for application to the staged ledger
    pub fn commands(&self) -> Vec<UserCommandWithStatus> {
        let mut commands = self.commands_pre_diff();
        commands.append(&mut self.commands_post_diff());
        commands
    }

    /// Zkapp user commands for application to the staged ledger
    pub fn zkapp_commands(&self) -> Vec<UserCommandWithStatus> {
        self.commands()
            .into_iter()
            .filter(|cmd| cmd.is_zkapp_command())
            .collect()
    }

    pub fn commands_pre_diff(&self) -> Vec<UserCommandWithStatus> {
        match self {
            Self::V1(v1) => v1
                .staged_ledger_diff
                .diff
                .t
                .0
                .t
                .t
                .commands
                .iter()
                .cloned()
                .map(|c| UserCommandWithStatus::V1(Box::new(c)))
                .collect(),
            Self::V2(v2) => v2.staged_ledger_diff.diff[0]
                .iter()
                .flat_map(|d| d.commands.to_owned())
                .map(UserCommandWithStatus::from)
                .collect(),
        }
    }

    pub fn commands_post_diff(&self) -> Vec<UserCommandWithStatus> {
        match self {
            Self::V1(v1) => v1
                .staged_ledger_diff
                .diff
                .t
                .1
                .as_ref()
                .map_or(vec![], |diff| {
                    diff.t
                        .t
                        .commands
                        .iter()
                        .cloned()
                        .map(|c| UserCommandWithStatus::V1(Box::new(c)))
                        .collect()
                }),
            Self::V2(v2) => v2.staged_ledger_diff.diff[1]
                .as_ref()
                .map_or(vec![], |diff| {
                    diff.commands
                        .iter()
                        .cloned()
                        .map(UserCommandWithStatus::from)
                        .collect()
                }),
        }
    }

    /// Returns the vector of user command hashes
    pub fn command_hashes(&self) -> Vec<TxnHash> {
        self.commands()
            .iter()
            .map(|cmd| cmd.txn_hash().expect("command hash"))
            .collect()
    }

    // fees

    /// Computes total fees for all user commands in block
    pub fn tx_fees(&self) -> u64 {
        self.commands().into_iter().map(|cmd| cmd.fee()).sum()
    }

    /// Computes total fees for all SNARK work in block
    pub fn snark_fees(&self) -> u64 {
        self.completed_works()
            .into_iter()
            .map(|work| work.fee.0)
            .sum()
    }

    /// Returns the pair of
    /// - new pk balances (after applying coinbase, before fee transfers)
    /// - new coinbase receiver option
    pub fn accounts_created(
        &self,
    ) -> (
        BTreeMap<PublicKey, BTreeMap<TokenAddress, u64>>,
        Option<PublicKey>,
    ) {
        let mut new_coinbase_receiver = None;
        let mut account_balances = BTreeMap::new();

        // maybe coinbase receiver
        if let Some(bal) = self.coinbase_receiver_balance() {
            let coinbase_reward = self.coinbase_reward();

            if [
                (Amount(coinbase_reward) - MAINNET_ACCOUNT_CREATION_FEE).0,
                // supercharged
                (Amount(2 * coinbase_reward) - MAINNET_ACCOUNT_CREATION_FEE).0,
            ]
            .contains(&bal)
            {
                account_balances.insert(
                    self.coinbase_receiver(),
                    BTreeMap::from([(TokenAddress::default(), bal)]),
                );
                new_coinbase_receiver = Some(self.coinbase_receiver());
            }
        }

        // from user commands
        match self {
            Self::V1(_) => self.commands().iter().for_each(|cmd| {
                let status = cmd.status_data();
                if status.fee_payer_account_creation_fee_paid().is_some() {
                    account_balances.insert(
                        cmd.fee_payer_pk(),
                        BTreeMap::from([(
                            TokenAddress::default(),
                            status.fee_payer_balance().unwrap_or_default(),
                        )]),
                    );
                } else if status.receiver_account_creation_fee_paid().is_some() {
                    account_balances.insert(
                        cmd.receiver().first().expect("receiver").to_owned(),
                        BTreeMap::from([(
                            TokenAddress::default(),
                            status.receiver_balance().unwrap_or_default(),
                        )]),
                    );
                }
            }),
            Self::V2(_) => self.accounts_created_v2().into_iter().for_each(
                |AccountCreated {
                     public_key,
                     token,
                     creation_fee,
                 }| {
                    if let Some(pk_token_account_creation_fee) =
                        account_balances.get_mut(&public_key)
                    {
                        pk_token_account_creation_fee.insert(token, creation_fee.0);
                    } else {
                        account_balances
                            .insert(public_key, BTreeMap::from([(token, creation_fee.0)]));
                    }
                },
            ),
        }

        (account_balances, new_coinbase_receiver)
    }

    //////////////////////
    // Blockchain state //
    //////////////////////

    pub fn timestamp(&self) -> u64 {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .blockchain_state
                    .t
                    .t
                    .timestamp
                    .t
                    .t
            }
            Self::V2(v2) => v2.protocol_state.body.blockchain_state.timestamp.0,
        }
    }

    pub fn snarked_ledger_hash(&self) -> LedgerHash {
        match self {
            Self::V1(v1) => LedgerHash::from_hashv1(
                v1.protocol_state
                    .body
                    .t
                    .t
                    .blockchain_state
                    .t
                    .t
                    .snarked_ledger_hash
                    .to_owned(),
            ),
            // Mina's `Blockchain_state.snarked_ledger_hash`: the first pass
            // ledger of the target of the ledger proof statement
            Self::V2(v2) => v2
                .protocol_state
                .body
                .blockchain_state
                .ledger_proof_statement
                .target
                .first_pass_ledger
                .to_owned(),
        }
    }

    pub fn staged_ledger_hash(&self) -> LedgerHash {
        match self {
            Self::V1(v1) => LedgerHash::from_hashv1(
                v1.protocol_state
                    .body
                    .t
                    .t
                    .blockchain_state
                    .t
                    .t
                    .staged_ledger_hash
                    .t
                    .t
                    .non_snark
                    .t
                    .ledger_hash
                    .to_owned(),
            ),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .blockchain_state
                .staged_ledger_hash
                .non_snark
                .ledger_hash
                .to_owned(),
        }
    }

    pub fn completed_works(&self) -> Vec<SnarkWorkSummary> {
        let mut completed_works = self.completed_works_post_diff().unwrap_or_default();
        completed_works.append(&mut self.completed_works_pre_diff());
        completed_works
    }

    pub fn completed_works_pre_diff(&self) -> Vec<SnarkWorkSummary> {
        match self {
            Self::V1(v1) => v1
                .staged_ledger_diff
                .diff
                .t
                .0
                .t
                .t
                .completed_works
                .iter()
                .map(|w| w.t.to_owned().into())
                .collect(),
            Self::V2(v2) => v2.staged_ledger_diff.diff[0]
                .as_ref()
                .expect("V2 staged ledger pre-diff")
                .completed_works
                .iter()
                .cloned()
                .map(|w| w.into())
                .collect(),
        }
    }

    pub fn completed_works_post_diff(&self) -> Option<Vec<SnarkWorkSummary>> {
        match self {
            Self::V1(v1) => v1.staged_ledger_diff.diff.t.1.as_ref().map(|d| {
                d.t.t
                    .completed_works
                    .iter()
                    .map(|w| w.t.to_owned().into())
                    .collect()
            }),
            Self::V2(v2) => v2.staged_ledger_diff.diff[1].as_ref().map(|d| {
                d.completed_works
                    .iter()
                    .cloned()
                    .map(|w| w.into())
                    .collect()
            }),
        }
    }

    pub fn pre_diff_coinbase(&self) -> CoinbaseKind {
        match self {
            Self::V1(v1) => match &v1.staged_ledger_diff.diff.t.0.t.t.coinbase.t {
                mina_rs::CoinBase::None => CoinbaseKind::Zero,
                mina_rs::CoinBase::Coinbase(cb) => CoinbaseKind::One(cb.as_ref().map(|cb| {
                    let mina_rs::CoinBaseFeeTransfer { receiver_pk, fee } = cb.t.t.to_owned();
                    CoinbaseFeeTransfer {
                        receiver_pk: PublicKey::from(receiver_pk),
                        fee: fee.inner().inner(),
                    }
                })),
                mina_rs::CoinBase::CoinbaseAndFeeTransferViaCoinbase(fst, snd) => {
                    CoinbaseKind::Two(
                        fst.as_ref().map(|c| c.t.t.to_owned().into()),
                        snd.as_ref().map(|c| c.t.t.to_owned().into()),
                    )
                }
            },
            Self::V2(v2) => v2.staged_ledger_diff.diff[0]
                .as_ref()
                .expect("V2 staged ledger pre diff")
                .coinbase
                .to_owned()
                .into(),
        }
    }

    pub fn post_diff_coinbase(&self) -> Option<CoinbaseKind> {
        match self {
            Self::V1(v1) => match v1
                .staged_ledger_diff
                .diff
                .t
                .1
                .as_ref()
                .map(|diff| diff.t.t.coinbase.t.to_owned())
            {
                None => None,
                Some(mina_rs::CoinBase::None) => Some(CoinbaseKind::Zero),
                Some(mina_rs::CoinBase::Coinbase(x)) => Some(CoinbaseKind::One(x.map(|cb| {
                    let mina_rs::CoinBaseFeeTransfer { receiver_pk, fee } = cb.inner().inner();
                    CoinbaseFeeTransfer {
                        receiver_pk: PublicKey::from(receiver_pk),
                        fee: fee.inner().inner(),
                    }
                }))),
                Some(mina_rs::CoinBase::CoinbaseAndFeeTransferViaCoinbase(x, y)) => {
                    Some(CoinbaseKind::Two(
                        x.map(|c| c.inner().inner().into()),
                        y.map(|c| c.inner().inner().into()),
                    ))
                }
            },
            Self::V2(v2) => v2.staged_ledger_diff.diff[1]
                .as_ref()
                .map(|diff| diff.coinbase.to_owned().into()),
        }
    }

    pub fn coinbase_receiver_balance(&self) -> Option<u64> {
        match self {
            Self::V1(v1) => {
                for internal_balance in v1
                    .staged_ledger_diff
                    .diff
                    .t
                    .0
                    .t
                    .t
                    .internal_command_balances
                    .iter()
                {
                    if let mina_rs::InternalCommandBalanceData::CoinBase(ref v1) =
                        internal_balance.t
                    {
                        return Some(v1.t.coinbase_receiver_balance.t.t.t);
                    }
                }
                None
            }
            Self::V2(_v2) => None,
        }
    }

    pub fn internal_command_balances(&self) -> Vec<mina_rs::InternalCommandBalanceData> {
        match self {
            Self::V1(v1) => v1
                .staged_ledger_diff
                .diff
                .t
                .0
                .t
                .t
                .internal_command_balances
                .iter()
                .map(|bal| bal.t.to_owned())
                .collect(),
            Self::V2(_v2) => vec![], // this data does not exist in V2 PCBs
        }
    }

    pub fn fee_transfer_balances(&self) -> Vec<(u64, Option<u64>)> {
        let mut res = vec![];
        for internal_balance in self.internal_command_balances() {
            if let mina_rs::InternalCommandBalanceData::FeeTransfer(x) = internal_balance {
                res.push((
                    x.t.receiver1_balance.t.t.t,
                    x.t.receiver2_balance.map(|balance| balance.t.t.t),
                ));
            }
        }
        res
    }

    /////////////////
    // Public keys //
    /////////////////

    pub fn consensus_public_keys(&self) -> HashSet<PublicKey> {
        HashSet::from([
            self.block_creator(),
            self.coinbase_receiver(),
            self.block_stake_winner(),
        ])
    }

    /// All applied & failed command public keys
    pub fn all_command_public_keys(&self) -> Vec<PublicKey> {
        let mut pk_set: HashSet<PublicKey> = self.consensus_public_keys();

        // add keys from all commands
        let commands = self.commands();
        commands.iter().for_each(|command| {
            let mut pks = vec![command.sender(), command.fee_payer_pk(), command.signer()];
            pks.append(&mut command.receiver());
            add_keys(&mut pk_set, pks);
        });

        let mut pks: Vec<PublicKey> = pk_set.into_iter().collect();
        pks.sort();
        pks
    }

    /// Prover public keys for completed SNARK work
    pub fn prover_keys(&self) -> Vec<PublicKey> {
        let mut pk_set: HashSet<PublicKey> = self.consensus_public_keys();

        // add prover keys from completed SNARK work
        let completed_works = self.completed_works();
        completed_works.iter().for_each(|work| {
            pk_set.insert(work.prover.to_owned());
        });

        let mut pks: Vec<PublicKey> = pk_set.into_iter().collect();
        pks.sort();
        pks
    }

    /// Vec of public keys which send or receive funds in applied commands and
    /// coinbase
    pub fn active_public_keys(&self) -> Vec<PublicKey> {
        // block creator and block stake winner
        let mut public_keys: HashSet<PublicKey> =
            HashSet::from([self.block_creator(), self.block_stake_winner()]);

        // coinbase receiver if coinbase is applied
        if Coinbase::from_precomputed(self).is_applied() {
            public_keys.insert(self.coinbase_receiver());
        }

        // applied commands
        self.commands()
            .iter()
            .filter(|cmd| cmd.is_applied())
            .for_each(|command| {
                let mut pks = vec![command.sender(), command.fee_payer_pk(), command.signer()];

                pks.append(&mut command.receiver());
                add_keys(&mut public_keys, pks);
            });

        let mut pks: Vec<PublicKey> = public_keys.into_iter().collect();
        pks.sort();

        pks
    }

    pub fn all_public_keys(&self) -> Vec<PublicKey> {
        let mut public_keys: HashSet<PublicKey> =
            self.all_command_public_keys().into_iter().collect();
        add_keys(&mut public_keys, self.prover_keys());

        let mut public_keys: Vec<PublicKey> = public_keys.into_iter().collect();
        public_keys.sort();

        public_keys
    }

    pub fn genesis_state_hash(&self) -> StateHash {
        let state_hash = self.state_hash();
        if state_hash.0 == MAINNET_GENESIS_HASH
            || state_hash.0 == HARDFORK_GENESIS_HASH
            || state_hash.0 == DEVNET_GENESIS_HASH
            || state_hash.0 == MAINNET_MESA_GENESIS_HASH
        {
            return state_hash;
        }

        match self {
            Self::V1(v1) => {
                StateHash::from_hashv1(v1.protocol_state.body.t.t.genesis_state_hash.to_owned())
            }
            Self::V2(v2) => v2.protocol_state.body.genesis_state_hash.to_owned(),
        }
    }

    /// The coinbase reward is a per-chain protocol constant: the mesa protocol
    /// (devnet and mainnet, since their forks) pays 360 MINA, the chains before
    /// it 720. Selected by genesis hash, like the rest of the network dispatch.
    pub fn coinbase_reward(&self) -> u64 {
        let genesis_state_hash = self.genesis_state_hash();
        if genesis_state_hash.0 == DEVNET_GENESIS_HASH
            || genesis_state_hash.0 == MAINNET_MESA_GENESIS_HASH
        {
            MESA_COINBASE_REWARD
        } else {
            MAINNET_COINBASE_REWARD
        }
    }

    /////////////////////
    // Consensus state //
    /////////////////////

    pub fn total_currency(&self) -> u64 {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .total_currency
                    .t
                    .t
            }
            Self::V2(v2) => v2.protocol_state.body.consensus_state.total_currency.0,
        }
    }

    pub fn block_creator(&self) -> PublicKey {
        match self {
            Self::V1(v1) => v1
                .protocol_state
                .body
                .t
                .t
                .consensus_state
                .t
                .t
                .block_creator
                .to_owned()
                .into(),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .block_creator
                .to_owned(),
        }
    }

    pub fn block_stake_winner(&self) -> PublicKey {
        match self {
            Self::V1(v1) => v1
                .protocol_state
                .body
                .t
                .t
                .consensus_state
                .t
                .t
                .block_stake_winner
                .to_owned()
                .into(),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .block_stake_winner
                .to_owned(),
        }
    }

    pub fn has_ancestor_in_same_checkpoint_window(&self) -> bool {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .has_ancestor_in_same_checkpoint_window
            }
            Self::V2(v2) => {
                v2.protocol_state
                    .body
                    .consensus_state
                    .has_ancestor_in_same_checkpoint_window
            }
        }
    }

    pub fn coinbase_receiver(&self) -> PublicKey {
        match self {
            Self::V1(v1) => v1
                .protocol_state
                .body
                .t
                .t
                .consensus_state
                .t
                .t
                .coinbase_receiver
                .to_owned()
                .into(),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .coinbase_receiver
                .to_owned(),
        }
    }

    pub fn supercharge_coinbase(&self) -> bool {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .supercharge_coinbase
            }
            Self::V2(_) => {
                // no supercharge rewards after hardfork
                false
            }
        }
    }

    pub fn global_slot_since_genesis(&self) -> u32 {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .global_slot_since_genesis
                    .t
                    .t
            }
            Self::V2(v2) => {
                v2.protocol_state
                    .body
                    .consensus_state
                    .global_slot_since_genesis
                    .0
            }
        }
    }

    /// The block's slot within its epoch: its slot since the last hard fork
    /// modulo the slots per epoch, as the protocol counts epochs
    pub fn epoch_slot(&self) -> u32 {
        match self {
            Self::V1(v1) => {
                let slot = &v1.protocol_state.body.t.t.consensus_state.t.t.curr_global_slot.t.t;
                slot.slot_number.t.t % slot.slots_per_epoch.t.t
            }
            Self::V2(v2) => {
                let slot = &v2
                    .protocol_state
                    .body
                    .consensus_state
                    .curr_global_slot_since_hard_fork;
                slot.slot_number.0 % slot.slots_per_epoch.0
            }
        }
    }

    pub fn min_window_density(&self) -> u32 {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .min_window_density
                    .t
                    .t
            }
            Self::V2(v2) => v2.protocol_state.body.consensus_state.min_window_density.0,
        }
    }

    // next epoch data

    pub fn next_epoch_seed(&self) -> String {
        match self {
            Self::V1(v1) => EpochSeed::from_hashv1(
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .next_epoch_data
                    .t
                    .t
                    .seed
                    .to_owned(),
            ),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .next_epoch_data
                .seed
                .to_owned(),
        }
    }

    pub fn next_epoch_ledger_hash(&self) -> LedgerHash {
        match self {
            Self::V1(v1) => LedgerHash::from_hashv1(
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .next_epoch_data
                    .t
                    .t
                    .ledger
                    .t
                    .t
                    .hash
                    .to_owned(),
            ),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .next_epoch_data
                .ledger
                .hash
                .to_owned(),
        }
    }

    pub fn next_epoch_length(&self) -> u32 {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .next_epoch_data
                    .t
                    .t
                    .epoch_length
                    .t
                    .t
            }
            Self::V2(v2) => {
                v2.protocol_state
                    .body
                    .consensus_state
                    .next_epoch_data
                    .epoch_length
                    .0
            }
        }
    }

    pub fn next_epoch_total_currency(&self) -> u64 {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .next_epoch_data
                    .t
                    .t
                    .ledger
                    .t
                    .t
                    .total_currency
                    .t
                    .t
            }
            Self::V2(v2) => {
                v2.protocol_state
                    .body
                    .consensus_state
                    .next_epoch_data
                    .ledger
                    .total_currency
                    .0
            }
        }
    }

    pub fn next_epoch_start_checkpoint(&self) -> StateHash {
        match self {
            Self::V1(v1) => StateHash::from_hashv1(
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .next_epoch_data
                    .t
                    .t
                    .start_checkpoint
                    .to_owned(),
            ),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .next_epoch_data
                .start_checkpoint
                .to_owned(),
        }
    }

    pub fn next_epoch_lock_checkpoint(&self) -> StateHash {
        match self {
            Self::V1(v1) => StateHash::from_hashv1(
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .next_epoch_data
                    .t
                    .t
                    .lock_checkpoint
                    .to_owned(),
            ),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .next_epoch_data
                .lock_checkpoint
                .to_owned(),
        }
    }

    // staking epoch data

    pub fn staking_epoch_length(&self) -> u32 {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .next_epoch_data
                    .t
                    .t
                    .epoch_length
                    .t
                    .t
            }
            Self::V2(v2) => {
                v2.protocol_state
                    .body
                    .consensus_state
                    .next_epoch_data
                    .epoch_length
                    .0
            }
        }
    }

    pub fn staking_epoch_ledger_hash(&self) -> LedgerHash {
        match self {
            Self::V1(v1) => LedgerHash::from_hashv1(
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .staking_epoch_data
                    .t
                    .t
                    .ledger
                    .t
                    .t
                    .hash
                    .to_owned(),
            ),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .staking_epoch_data
                .ledger
                .hash
                .to_owned(),
        }
    }

    pub fn staking_epoch_seed(&self) -> String {
        match self {
            Self::V1(v1) => EpochSeed::from_hashv1(
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .staking_epoch_data
                    .t
                    .t
                    .seed
                    .to_owned(),
            ),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .staking_epoch_data
                .seed
                .to_owned(),
        }
    }

    pub fn staking_epoch_total_currency(&self) -> u64 {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .staking_epoch_data
                    .t
                    .t
                    .ledger
                    .t
                    .t
                    .total_currency
                    .t
                    .t
            }
            Self::V2(v2) => {
                v2.protocol_state
                    .body
                    .consensus_state
                    .staking_epoch_data
                    .ledger
                    .total_currency
                    .0
            }
        }
    }

    pub fn staking_epoch_start_checkpoint(&self) -> StateHash {
        match self {
            Self::V1(v1) => StateHash::from_hashv1(
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .staking_epoch_data
                    .t
                    .t
                    .start_checkpoint
                    .to_owned(),
            ),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .staking_epoch_data
                .start_checkpoint
                .to_owned(),
        }
    }

    pub fn staking_epoch_lock_checkpoint(&self) -> StateHash {
        match self {
            Self::V1(v1) => StateHash::from_hashv1(
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .staking_epoch_data
                    .t
                    .t
                    .lock_checkpoint
                    .to_owned(),
            ),
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .staking_epoch_data
                .lock_checkpoint
                .to_owned(),
        }
    }

    pub fn epoch_count(&self) -> u32 {
        match self {
            Self::V1(v1) => {
                v1.protocol_state
                    .body
                    .t
                    .t
                    .consensus_state
                    .t
                    .t
                    .epoch_count
                    .t
                    .t
            }
            Self::V2(v2) => v2.protocol_state.body.consensus_state.epoch_count.0,
        }
    }

    /// Base64 encoded string
    pub fn last_vrf_output(&self) -> String {
        match self {
            Self::V1(v1) => {
                let last_vrf_output = VrfOutput::new(
                    v1.protocol_state
                        .body
                        .t
                        .t
                        .consensus_state
                        .t
                        .t
                        .last_vrf_output
                        .t
                        .0
                        .to_owned(),
                );
                last_vrf_output.base64_encode()
            }
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .last_vrf_output
                .base64_encode(),
        }
    }

    /// Blake2b hex digest of last_vrf_output
    pub fn hash_last_vrf_output(&self) -> VrfOutput {
        match self {
            Self::V1(v1) => {
                let last_vrf_output = VrfOutput::new(
                    v1.protocol_state
                        .body
                        .t
                        .t
                        .consensus_state
                        .t
                        .t
                        .last_vrf_output
                        .t
                        .0
                        .to_owned(),
                );
                VrfOutput::new(last_vrf_output.hex_digest())
            }
            Self::V2(v2) => v2
                .protocol_state
                .body
                .consensus_state
                .last_vrf_output
                .to_owned(),
        }
    }

    /// Returns the map of username updates in the block
    pub fn username_updates(&self) -> UsernameUpdate {
        let mut updates = HashMap::new();

        self.commands().iter().for_each(|cmd| {
            // check for the special name service txns
            if cmd.is_applied() {
                let sender = cmd.sender();
                let receivers = cmd.receiver();

                for receiver in receivers {
                    let memo = cmd.memo();

                    if memo.starts_with(NAME_SERVICE_MEMO_PREFIX)
                        && (receiver.0 == MINA_EXPLORER_NAME_SERVICE_ADDRESS
                            || receiver.0 == MINA_SEARCH_NAME_SERVICE_ADDRESS)
                    {
                        updates.insert(
                            sender.to_owned(),
                            memo[NAME_SERVICE_MEMO_PREFIX.len()..].into(),
                        );
                    }
                }
            }
        });

        UsernameUpdate(updates)
    }

    pub fn with_canonicity(&self, canonicity: Canonicity) -> PrecomputedBlockWithCanonicity {
        match self {
            Self::V1(v1) => {
                PrecomputedBlockWithCanonicity::V1(Box::new(PrecomputedBlockWithCanonicityV1 {
                    canonicity: Some(canonicity),
                    network: v1.network.to_owned(),
                    state_hash: v1.state_hash.to_owned(),
                    blockchain_length: v1.blockchain_length.to_owned(),
                    scheduled_time: v1.scheduled_time.to_owned(),
                    protocol_state: v1.protocol_state.to_owned(),
                    staged_ledger_diff: v1.staged_ledger_diff.to_owned(),
                }))
            }
            Self::V2(pcb_v2) => {
                PrecomputedBlockWithCanonicity::V2(Box::new(PrecomputedBlockWithCanonicityV2 {
                    canonicity: Some(canonicity),
                    network: pcb_v2.network.to_owned(),
                    state_hash: pcb_v2.state_hash.to_owned(),
                    blockchain_length: pcb_v2.blockchain_length,
                    scheduled_time: pcb_v2.scheduled_time,
                    protocol_state: pcb_v2.protocol_state.to_owned(),
                    staged_ledger_diff: pcb_v2.staged_ledger_diff.to_owned(),
                }))
            }
        }
    }

    pub fn summary(&self) -> String {
        format!(
            "{}-{}-{}",
            self.network(),
            self.blockchain_length(),
            self.state_hash()
        )
    }

    pub fn state_hash(&self) -> StateHash {
        match self {
            PrecomputedBlock::V1(v1) => v1.state_hash.to_owned(),
            PrecomputedBlock::V2(v2) => v2.state_hash.to_owned(),
        }
    }

    pub fn blockchain_length(&self) -> u32 {
        match self {
            PrecomputedBlock::V1(v1) => v1.blockchain_length.0,
            PrecomputedBlock::V2(v2) => v2.blockchain_length.0,
        }
    }

    pub fn network(&self) -> Network {
        match self {
            PrecomputedBlock::V1(v1) => v1.network.to_owned(),
            PrecomputedBlock::V2(v2) => v2.network.to_owned(),
        }
    }

    pub fn version(&self) -> PcbVersion {
        match self {
            Self::V1(_) => PcbVersion::V1,
            // the encoding follows from the chain the block came from, so the
            // block does not have to carry it
            Self::V2(v2) => PcbVersion::V2(CurrencyEncoding::for_chain(
                &v2.network,
                &self.genesis_state_hash(),
            )),
        }
    }
}

/////////////////
// Conversions //
/////////////////

impl std::cmp::PartialOrd for PrecomputedBlock {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::cmp::Ord for PrecomputedBlock {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        let self_block: Block = self.into();
        let other_block: Block = other.into();
        self_block.cmp(&other_block)
    }
}

impl std::cmp::Eq for PrecomputedBlock {}

impl std::fmt::Display for PcbVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::V1 => write!(f, "v1"),
            Self::V2(_) => write!(f, "v2"),
        }
    }
}

fn add_keys(pks: &mut HashSet<PublicKey>, new_pks: Vec<PublicKey>) {
    for pk in new_pks {
        pks.insert(pk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use hex_literal::hex;
    use std::path::PathBuf;

    #[test]
    fn snarked_ledger_hash_is_the_first_pass_target_of_the_ledger_proof() -> anyhow::Result<()> {
        // Mina's `Blockchain_state.snarked_ledger_hash` is the first pass
        // ledger of the target of the block's ledger proof statement; the
        // next epoch ledger is taken from it at an epoch change
        let version = PcbVersion::V2(CurrencyEncoding::DecimalMina);
        for (path, snarked) in [
            (
                "./tests/data/devnet/devnet-587491-3NLeYAKahDjfbtnJetWiEnQXfGSukVt87ER8tbkXPJJwGkYDnieG.json",
                "jwU1th6nqyCfuuMmMD26EeMScWwnNhF8wPrHyFLyEoBfh8qFSFo",
            ),
            (
                "./tests/data/archive_compat/devnet-595435-3NKNLjvNM21jutS93Mfvj2zwd9Ddwkap13GBSySxaaJuWZVyRwqz.json",
                "jwNdJ9MzeMUnu6qGdErpmGf9GAQRTuQWGzwSY2wwVmPoGd7jRBu",
            ),
        ] {
            let block = PrecomputedBlock::parse_file(&PathBuf::from(path), version.clone())?;
            assert_eq!(block.snarked_ledger_hash().0, snarked, "{path}");
        }
        Ok(())
    }

    #[test]
    fn epoch_slot_is_the_slot_since_the_hard_fork_within_its_epoch() -> anyhow::Result<()> {
        let mesa = PcbVersion::V2(CurrencyEncoding::DecimalMina);
        for (path, version, slot) in [
            // mainnet before its first fork: global slot 155140, epoch 21
            ("./tests/data/sequential_blocks/mainnet-105489-3NLFXtdzaFW2WX6KgrxMjL4enE4pCa9hAsVUPm47PT6337SXgBGh.json", PcbVersion::V1, 5200),
            // devnet after its fork: global slot 861214, 1654 since the fork
            ("./tests/data/devnet/devnet-546365-3NLP4wdhHVC6iPJPui2yZhL2BWbLMMqJNyBBVzYTpYvp7HP878Bd.json", mesa.clone(), 1654),
            // mainnet after its fork
            ("./tests/data/mainnet-mesa/mainnet-548185-3NKrDP9Sp2e9QjRDMYPuG8nsQwto4u5NwBreZ64fyhNtNTGGiN2i.json", mesa, 95),
        ] {
            let block = PrecomputedBlock::parse_file(&PathBuf::from(path), version)?;
            assert_eq!(block.epoch_slot(), slot, "{path}");
        }
        Ok(())
    }

    #[test]
    fn vrf_output_v1() -> anyhow::Result<()> {
        let path: PathBuf = "./tests/data/sequential_blocks/mainnet-105489-3NLFXtdzaFW2WX6KgrxMjL4enE4pCa9hAsVUPm47PT6337SXgBGh.json".into();
        let block = PrecomputedBlock::parse_file(&path, PcbVersion::V1)?;

        assert_eq!(
            block.last_vrf_output(),
            "bgHnww8tqHDhk3rBpW9tse_L_WPup7yKDKigNvoeBwA=".to_string()
        );

        assert_eq!(
            block.hash_last_vrf_output(),
            VrfOutput::new(
                hex!("7b0bc721df63c1eabf5b85c0e05e952c6b06c1aa101db1ed3acea4faaf8420c4").to_vec()
            )
        );
        Ok(())
    }

    #[test]
    fn vrf_output_v2() -> anyhow::Result<()> {
        let path = PathBuf::from("./tests/data/berkeley/sequential_blocks/berkeley-2-3NLBi19dn8P4Fm5UZgd2gdmi1WbuxyM1uuk2ci1zEwP4iEijHEwJ.json");
        let pcb = PrecomputedBlock::parse_file(&path, PcbVersion::V2(CurrencyEncoding::Nanomina))?;

        assert_eq!(
            pcb.last_vrf_output(),
            "rWxD4L_t-VXaoDDVJipD5OR9OU6X4T6WwEWCxvoEAAA=".to_string()
        );
        Ok(())
    }

    #[test]
    fn parses_non_utf8_block() -> anyhow::Result<()> {
        // Real precomputed blocks carry raw (non-UTF-8) bytes — e.g. `sok_digest`
        // on any block with SNARK work. Strict `from_slice` rejects those, which
        // would wedge ingestion on the first canonical SNARK-work block, so
        // `from_file_contents` must accept them. (Regression.)
        let path = PathBuf::from("./tests/data/misc_blocks/mainnet-360930-3NL3mVAEwJuBS8F3fMWBZZRjQC4JBzdGTD7vN5SqizudnkPKsRyi.json");
        let (network, blockchain_length, state_hash) = extract_network_height_hash(&path);

        // inject a raw 0xD8 byte inside the `body_reference` string value
        let mut bytes = std::fs::read(&path)?;
        let needle = b"\"body_reference\":\"";
        let at = bytes
            .windows(needle.len())
            .position(|w| w == needle)
            .expect("body_reference present")
            + needle.len();
        bytes.insert(at, 0xD8);

        // the bytes are now invalid UTF-8 (strict from_slice would fail) ...
        assert!(std::str::from_utf8(&bytes).is_err());
        // ... but the block must still parse
        let block =
            PrecomputedBlock::new(network, blockchain_length, state_hash, bytes, PcbVersion::V2(CurrencyEncoding::Nanomina))?;
        assert_eq!(block.blockchain_length(), 360930);
        Ok(())
    }

    #[test]
    fn accounts_created_v2() -> anyhow::Result<()> {
        let path = PathBuf::from("./tests/data/misc_blocks/mainnet-360930-3NL3mVAEwJuBS8F3fMWBZZRjQC4JBzdGTD7vN5SqizudnkPKsRyi.json");
        let pcb = PrecomputedBlock::parse_file(&path, PcbVersion::V2(CurrencyEncoding::Nanomina))?;

        // expected accounts created
        let expect = vec![AccountCreated {
            public_key: "B62qnVLedrzTUMZME91WKbNw3qJ3hw7cc5PeK6RR3vH7RTFTsVbiBj4".into(),
            token: TokenAddress::new("xosVXFFDvDiKvHSDAaHvrTSRtoa5Graf2J7LM5Smb4GNTrT2Hn").unwrap(),
            creation_fee: Amount(1000000000),
        }];

        assert_eq!(pcb.accounts_created_v2(), expect);
        Ok(())
    }

    #[test]
    fn username_updates() -> anyhow::Result<()> {
        let path = PathBuf::from("./tests/data/misc_blocks/mainnet-2704-3NLgCqncc6Ct4dcuhaG3ANQbfWwQCxMXu4MJjwGgRKxs6p8vQsZf.json");
        let pcb = PrecomputedBlock::parse_file(&path, PcbVersion::V1)?;

        let expect = UsernameUpdate(HashMap::from([(
            "B62qpqCBExtxzfHUPkmrrfmYhXZyg3V7pSmwuxHMzTi8E6gBbopauJS".into(),
            "Romek".into(),
        )]))
        .0;

        assert_eq!(pcb.username_updates().0, expect);
        Ok(())
    }

    /// This requires the BLOCKS_DIR environment variable to be set.
    #[test]
    #[ignore = "potentially long running test"]
    fn test_parse_blocks_dir() -> anyhow::Result<()> {
        use rayon::prelude::*;
        use std::{
            path::PathBuf,
            sync::atomic::{AtomicUsize, Ordering},
            time::Instant,
        };

        let start_time = Instant::now();
        println!("Starting block parsing at {}", chrono::Local::now());

        // Get blocks directory with better error handling
        let blocks_dir = std::env::var("BLOCKS_DIR")
            .map(PathBuf::from)
            .map_err(|_| anyhow::anyhow!("BLOCKS_DIR environment variable must be set"))?;

        // Construct glob pattern more safely
        let pattern = blocks_dir.join("mainnet-*-*.json");
        let pattern_str = pattern
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Invalid path pattern"))?;

        // Collect paths with better error handling
        let paths: Vec<PathBuf> = glob::glob(pattern_str)?.filter_map(Result::ok).collect();

        let total_files = paths.len();
        let processed_count = AtomicUsize::new(0);
        let error_count = AtomicUsize::new(0);

        println!("Found {} files to parse", total_files);

        // Process files in parallel with better progress tracking
        paths
            .par_iter()
            .try_for_each(|path| -> anyhow::Result<()> {
                match PrecomputedBlock::from_path(path) {
                    Ok(_) => {
                        let count = processed_count.fetch_add(1, Ordering::Relaxed);
                        if count % 1000 == 0 {
                            println!("Processed {} files...", count);
                        }
                    }
                    Err(e) => {
                        error_count.fetch_add(1, Ordering::Relaxed);
                        eprintln!("Error parsing {:?}: {}", path, e);
                    }
                }

                Ok(())
            })?;

        let duration = start_time.elapsed();
        let errors = error_count.load(Ordering::Relaxed);
        let processed = processed_count.load(Ordering::Relaxed);

        println!("\nParsing Summary:");
        println!("Finished at: {}", chrono::Local::now());
        println!("Total time: {:.2?}", duration);
        println!("Files processed: {}/{}", processed, total_files);
        println!("Errors encountered: {}", errors);
        println!(
            "Average time per file: {:.2?}",
            duration / total_files as u32
        );
        println!(
            "Processing rate: {:.2} files/second",
            total_files as f64 / duration.as_secs_f64()
        );

        if errors > 0 {
            bail!("{} files failed to parse", errors)
        } else {
            Ok(())
        }
    }
}
