# Mina Indexer documentation

## Start here

- [getting-started.md](getting-started.md) — run one (or use the public devnet
  endpoint), gate on readiness, make your first GraphQL/REST query, and reach for a
  typed client. The five-minute path.
- [indexer-and-archive-node.md](indexer-and-archive-node.md) — how the indexer and
  the archive node differ, and which one to use.
- [queries.md](queries.md) — common GraphQL queries: accounts, transactions, blocks,
  tokens, zkApp events and actions.

## Operating & deploying

- [operating.md](operating.md) — run, configure (CLI + env reference), observe, and
  recover an instance.
- [disaster-recovery.md](disaster-recovery.md) — DR runbook: RTO/RPO, off-host backups
  ([`ops/dr/`](../ops/dr/)), restore procedures, and the failover playbook.
- [releasing.md](releasing.md) — the release process: rc tag, devnet check, final tag
  and release page.
- [../status/README.md](../status/README.md) — the public status page: live state,
  daily check results and roadmap.
- [../ops/README.md](../ops/README.md) — the turnkey per-network configless OCI images
  (mainnet / devnet).
- [../ops/OBSERVABILITY.md](../ops/OBSERVABILITY.md) — Prometheus metrics, structured
  logging, and periodic checkpoints.

## Design & internals

- [development-principles-and-practices.md](development-principles-and-practices.md)
- [indexer_store.md](indexer_store.md) — the speedb store layout.
- [canonical-chain-discovery.md](canonical-chain-discovery.md)
- [reorg-behavior.md](reorg-behavior.md) — reorg handling, the `canonical` flag vs
  finality (`k`), and which query results are provisional vs final.
- [ledger-calculations.md](ledger-calculations.md)
- [understanding-mainnet-transaction-fees.md](understanding-mainnet-transaction-fees.md)
- [user-commands.md](user-commands.md)
- [state/](state/) — the witness tree and how blocks are added to it.
- [features/](features/) — feature-specific notes.

## For coding agents

- [../CLAUDE.md](../CLAUDE.md) — architecture, build/test loop, and gotchas.
