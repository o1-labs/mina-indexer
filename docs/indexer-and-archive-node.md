# The Mina Indexer and the archive node

Both serve Mina chain history over an API, and they overlap. This page says
how they differ and which one to use.

## What each one is

**The archive node** is part of the Mina node software. A Mina daemon sends it
the blocks it sees, and it writes them to a PostgreSQL database: blocks,
signed, internal and zkApp commands, and the accounts each block touched. It
keeps every block it was sent, orphaned ones included, with a chain status.
Other services read that database: Archive-Node-API serves zkApp `events` and
`actions` over GraphQL, and Rosetta reads it too. Running one means running a
daemon, the archive process and PostgreSQL.

**The Mina Indexer** reads precomputed blocks, the JSON files Mina nodes log
and o1-labs publishes in a public bucket. It needs no daemon and no database
server: it keeps its own embedded store, computes the ledgers itself, and
serves GraphQL and REST from one process. A new instance starts from a
published snapshot and follows the tip from the bucket.

## How they compare

| | Archive node | Mina Indexer |
|---|---|---|
| Input | blocks from a running daemon | precomputed blocks from a bucket or directory |
| Storage | PostgreSQL | embedded store (speedb) |
| Query surface | SQL; GraphQL through Archive-Node-API; Rosetta | GraphQL and REST ([schema](schema.graphql)) |
| Blocks kept | every block it received, with a chain status | every block it ingested, with a `canonical` flag |
| Ledger | balances of the accounts each block touched | every account at the best tip, staking ledgers per epoch, and the ledger at a given block |
| Lists and aggregates | write them in SQL | built in: accounts, token holders, stakes, top stakers and snarkers, time locks, charts, verification key history |
| zkApp events and actions | Archive-Node-API | the same `events(input:)` and `actions(input:)` queries, best chain only |
| Gaps | missed blocks stay missing until imported | the fetcher fills gaps from the bucket |

Both define finality the same way: a block is final once it is `k = 290` blocks
below the best tip. See [reorg-behavior.md](reorg-behavior.md).

## Differences to know when switching

- **Account update ids.** `accountUpdateId` and `zkappAccountUpdateIds` are row
  ids of the archive database, which no other service can reproduce. The
  indexer's are synthetic: unique within a block and related to each other the
  same way, but not equal to the archive's.
- **Raw data.** If you need ad hoc SQL over every command and account update,
  or Rosetta, run an archive node.

## Which one to use

- **An explorer, wallet or dashboard backend**: the indexer. It answers account
  lists, balances, holders and stakes directly, and covers the Blockberry
  surface ([blockberry-endpoint-coverage.md](features/blockberry-endpoint-coverage.md)).
- **A zkApp that reads its events and actions**: either. The indexer answers the
  Archive-Node-API query shape without a daemon or PostgreSQL.
- **Rosetta or SQL**: the archive node.

## How the indexer is checked against the archive

Every day the [Endpoint comparison](../.github/workflows/compare.yml) workflow
compares the public devnet indexer with the devnet Archive-Node-API over the
blocks both serve: block identity, transaction counts, and signed command
contents and hashes.
