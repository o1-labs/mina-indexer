# Common queries

GraphQL queries for wallet, explorer and dashboard backends. Send them to
`/graphql` on any instance, for example the public devnet one:

```bash
curl -s https://devnet-indexer.gcp.o1test.net/graphql \
  -H 'content-type: application/json' \
  -d '{"query": "{ networkState { maxBlockHeight { pendingMaxBlockHeight } } }"}'
```

or paste them into GraphiQL at `/graphql` in a browser. The full schema is
[schema.graphql](schema.graphql).

GraphQL amounts (balances, fees, amounts) are in nanomina: 1 MINA =
1,000,000,000. Lists take `limit` (default 100, capped at 1000) and `offset`; see
[features/graphql-pagination.md](features/graphql-pagination.md).

## Accounts

An account at the best tip:

```graphql
{
  accounts(query: { publicKey: "B62q..." }) {
    publicKey
    balance
    nonce
    delegate
    token
  }
}
```

This is the MINA account. For the account in another token, add
`token: "<token id>"` to the query.

The REST form gives the MINA account with the balance in MINA:

```bash
curl -s https://devnet-indexer.gcp.o1test.net/accounts/B62q...
```

## Transactions

The newest transactions an account sent (use `to` for the ones it received):

```graphql
{
  transactions(
    query: { from: "B62q...", canonical: true }
    sortBy: BLOCKHEIGHT_DESC
    limit: 20
  ) {
    hash
    kind
    from
    to
    amount
    fee
    nonce
    memoText
    failureReason
    blockHeight
    block { stateHash dateTime }
  }
}
```

`failureReason` is null for an applied transaction. `canonical: true` leaves
out transactions in blocks that are not on the best chain.

One transaction by hash:

```graphql
{
  transaction(query: { hash: "5J..." }) {
    hash
    kind
    blockHeight
    canonical
    failureReason
  }
}
```

## Blocks

The newest blocks:

```graphql
{
  blocks(sortBy: BLOCKHEIGHT_DESC, limit: 10) {
    blockHeight
    stateHash
    dateTime
    creator
    canonical
  }
}
```

The canonical block at a height:

```graphql
{
  blocks(query: { blockHeight: 610000, canonical: true }) {
    stateHash
    creator
    dateTime
    txFees
    snarkFees
  }
}
```

The best tip and the highest final block (`k = 290` below the tip; see
[reorg-behavior.md](reorg-behavior.md)):

```graphql
{
  networkState {
    maxBlockHeight { pendingMaxBlockHeight canonicalMaxBlockHeight }
  }
}
```

## Tokens

Tokens with their supply and symbol:

```graphql
{
  tokens(limit: 10) { token symbol supply owner }
}
```

The holders of a token:

```graphql
{
  tokenHolders(query: { token: "y3p..." }, limit: 20) {
    account { publicKey balance }
  }
}
```

## zkApp events and actions

From v0.4.11 the indexer answers the Archive-Node-API form of these queries:
one row per block, best chain only. `from` and `to` are block heights.

```graphql
{
  events(input: { address: "B62q...", from: 610000 }) {
    blockInfo { height stateHash timestamp }
    eventData { data }
  }
  actions(input: { address: "B62q...", from: 610000 }) {
    blockInfo { height }
    actionState { actionStateOne }
    actionData { data }
  }
}
```

See [indexer-and-archive-node.md](indexer-and-archive-node.md) for how these
differ from the archive's answers.

## Counts

Every list has a count companion (`blocksCount`, `transactionsCount`,
`accountsCount`, ...) for paging; see
[features/graphql-pagination.md](features/graphql-pagination.md). A count over
a broad query, such as every transaction, can be slow: give it a narrow query,
such as one account's transactions.
