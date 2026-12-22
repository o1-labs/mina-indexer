# Operating the Mina Indexer

How to run, configure, observe, and recover a Mina Indexer instance. For the design
internals see the other docs in this directory; for the turnkey container images see
[`ops/README.md`](../ops/README.md).

## Ways to run it

| Mode | Use it for | Pointer |
|------|------------|---------|
| **Configless OCI image** | Production / demos. `docker run` with zero flags. | [`ops/README.md`](../ops/README.md) |
| **`server start` directly** | Local dev, custom networks, custom block sources. | below |
| **Debian package** | systemd-managed host install. | [`ops/debian/`](../ops/debian/) + `mina-indexer.env` |

The fastest turnkey path:

```bash
docker run -d --name indexer -p 8080:8080 \
  -v indexer-mainnet:/data \
  ghcr.io/o1-labs/mina-indexer:<tag>-mainnet
```

A volume on `/data` is optional but recommended — the DB, fetched blocks, sockets, and
checkpoints live there and should survive restarts.

## Host requirements

Sizing is driven mostly by **disk**, not RAM. The figures below were measured on the
retired mesa-mut test network (full chain at tip 300579 on a 16-core / 62.5 GiB host);
the "small chain" disk column is that network.

| Tier | vCPU | RAM | Disk (small chain) | Disk (mainnet) | Use |
|------|------|-----|-----------------|----------------|-----|
| **Minimum viable** | 2 | 4 GB | 80 GB SSD | 250 GB SSD | low query traffic, tolerant of slow sync |
| **Recommended** | 4 | 8 GB | 100 GB SSD | 400 GB SSD | normal prod, healthy ingest + query headroom |
| **Heavy read load** | 8 | 8–16 GB | 150 GB SSD | 500 GB+ SSD | aggregations/`/summary`; front with read replicas |

**RAM** stays a steady **~1.9 GiB regardless of on-disk DB size or query load** — speedb
keeps a bounded block-cache working set and memory-maps the rest. 4 GB is a safe floor;
extra RAM mainly buys OS page cache, which cuts the cold-SST tail latency on aggregate
queries. The working set does **not** grow as the DB reaches tens of GB.

**CPU** is bursty, not sustained: near-zero when idle, **~1.5 cores during ingest**, and
peaks of **~4.4 cores under heavy query load**. A single vCPU is a real bottleneck — the
block fetcher, ingest and query traffic all contend for it, and the tip lags. Use
**≥ 2 vCPU** (4 recommended).

**Disk** is the variable that matters and must be **SSD/NVMe** — throughput is dominated
by random reads across SST files; spinning disk will not keep up. The mesa-mut chain was
~52 GB (30 GB speedb + 21 GB blocks + ~0.9 GB genesis) and grows with the chain; **mainnet
is several times larger** — budget generously.

> **`ulimit -n ≥ 4096` is mandatory** on any tier. The indexer keeps up to 3072 SST files
> open; a too-low file-descriptor limit will crash it. Set it before launch (systemd:
> `LimitNOFILE=`; Docker: `--ulimit nofile=4096`).

For heavy aggregate query traffic, keep a single writer and front it with **read
replicas** (the store's `read_only(primary, secondary)` mode + snapshot/restore seeding)
rather than scaling up one box — reads use a separate path and don't disturb ingestion.

## Running `server start` by hand

The indexer self-initializes: if `--database-dir` has no DB yet it builds one from
`--blocks-dir`; otherwise it opens and syncs. A typical live-following invocation:

```bash
mina-indexer --socket /data/mi.sock server start \
  --network mainnet \
  --genesis-hash 3NLntCRR9RvjtzP24Q1dRvdhmpjiPvfKGaJmAZuJgYoqGpevqDR7 \
  --genesis-ledger /data/mainnet-genesis-ledger.json \
  --database-dir /data/db \
  --blocks-dir /data/blocks \
  --block-source gs://mina_network_block_data \
  --web-port 8080
```

> **Network is chosen by `--genesis-hash`, not `--network`.** The hash selects the block
> parser version and chain config (see [CLAUDE.md](../CLAUDE.md)). Pass the matching hash
> for the network you intend to index. The networks rooted at a mesa fork (devnet
> 3NLT7n4L @545434, mainnet 3NLntCRR @548147) also need a `--genesis-ledger` state dump of
> that fork (see the `devnetGenesisGz` / `mainnetGenesisGz` pins in `flake.nix`). Only the
> V1 (3NKeMonc) and Berkeley (3NK4BpDS) mainnet roots use an embedded ledger.

## Block fetching

With `--block-source`, a fetcher task inside the indexer downloads blocks into
`--blocks-dir`. It does not write to the database: the directory watcher and the reconcile
pass ingest the files from there, as they ingest a block that you copy in by hand.

Each cycle (`--block-fetch-interval`) it:

1. **Fills gaps** — lists and downloads every block at the missing parent height of each
   dangling branch.
2. **Catches up and follows** — lists the source by height range above the best tip (250
   heights per request) and downloads the blocks that are not on disk, up to
   `--block-fetch-workers` at a time. While each range is full it continues at once, so a
   fresh or restored instance catches up in one cycle; it stops at most 1000 heights ahead
   of the best tip until ingest catches up.

Downloads go to hidden `.<name>.part` files and are renamed into place in height order, so
the watcher only sees complete files, parent-first. A source error is logged, counted in
`mina_indexer_fetch_failures_total` and retried on the next cycle; it never stops the
indexer.

The source must hold the heights from the root of the chain that you index. The public
`gs://mina_network_block_data` bucket has no mainnet blocks below 296166 and no devnet
blocks between 239699 and 552016; start such networks from a snapshot
(`MINA_SNAPSHOT_URL`), or use a `file://` mirror that has the missing heights.

## CLI flag reference (`server start`)

Shared database flags (`cli/database.rs`) plus server flags (`cli/server.rs`):

| Flag | Default | Meaning |
|------|---------|---------|
| `--genesis-hash <HASH>` | mainnet hash | Selects network/parser version. |
| `--genesis-ledger <FILE>` | embedded | State-dump ledger (required for devnet). |
| `--database-dir <DIR>` | `/var/lib/mina-indexer/database` | speedb data dir. |
| `--blocks-dir <DIR>` | — | Watched precomputed-block dir (ingest source). |
| `--staking-ledgers-dir <DIR>` | — | Optional staking-ledger dir. |
| `--block-source <SRC>` | — (no fetch) | Fetch blocks into `--blocks-dir` in-process from `gs://<bucket>` (public GCS) or `file://<dir>`. Objects must be named `<network>-<height>-<hash>.json`. See [Block fetching](#block-fetching). |
| `--block-fetch-interval <SEC>` | 60 | Seconds between fetch cycles (also the reconcile cadence). |
| `--block-fetch-workers <N>` | 16 | Max parallel block downloads. |
| `--blocks-retention-length <N>` | — (keep all) | Bound `--blocks-dir` growth: delete ingested block files below `tip − N` each cycle. Floored at `k=290`. See [Bounding block-dir growth](#bounding-block-dir-growth). |
| `--verify-block-exe <EXE>` | — | Trustless gate: ingest a block only if `EXE <network> <file>` exits 0 (fail-closed). |
| `--restore-from-checkpoint <DIR>` | — | Seed an empty `--database-dir` from `<DIR>/latest` before opening. |
| `--restore-force` | false | With the above, overwrite a non-empty `--database-dir`. |
| `--web-hostname <HOST>` | `0.0.0.0` | REST/GraphQL bind host. |
| `--web-port <PORT>` | `8080` | REST/GraphQL port. |
| `--log-level <LEVEL>` | info | Crate log level when `RUST_LOG` is unset. |
| `--canonical-threshold`, `--prune-interval`, `--ledger-cadence`, … | see `cli/database.rs` | Tuning knobs. |

Other subcommands: `server shutdown`, `database create|snapshot|restore|version|verify-integrity`,
the client query commands (`mina-indexer <query> …` against the running socket), and `version`.

### Checking a database for corruption

`database verify-integrity --database-dir <DIR>` opens the store **read-only** (safe to run
against a live indexer) and reports silent corruption: a schema-version mismatch, a missing
best tip, and — by walking the canonical chain from the store's root (the fork genesis block
on devnet and mainnet) to the best tip — any holes, canonical blocks missing from the
store, or broken parent linkage. It prints a summary (add `--json` for machine output) and
**exits non-zero** if any problem is found, so it drops into a cron/healthcheck:

```bash
mina-indexer database verify-integrity --database-dir /data/db || alert "indexer db integrity!"
```

## Environment variables

| Variable | Default | Effect |
|----------|---------|--------|
| `MINA_LOG_FORMAT` | human | `json` ⇒ one structured JSON log object per line (for Loki/ELK/Datadog). |
| `RUST_LOG` | unset | Standard `tracing`/`env_logger` filter; overrides `--log-level`. e.g. `warn,mina_indexer=debug`. |
| `MINA_CHECKPOINT_DIR` | unset | Enables periodic speedb checkpoints to `<dir>/latest`. |
| `MINA_CHECKPOINT_INTERVAL_SECS` | 3600 | Checkpoint cadence (hourly by default). |
| `MINA_SNAPSHOT_URL` | the o1Labs snapshot (images) | Images only: on first boot (no `/data/db`), restore this snapshot tar and catch up from its best tip instead of building from blocks. Defaults to `https://storage.googleapis.com/mina-indexer-snapshots/<network>/<network>-latest.tar`; set it empty to always build from blocks. See [Cold start from a published snapshot](#cold-start-from-a-published-snapshot). |
| `MINA_BLOCKS_RETENTION_LENGTH` | 1000 (images) | Block-file retention window the configless image entrypoints pass to `--blocks-retention-length`. Set `0` to disable and keep every block. |
| `GIT_COMMIT_HASH` | — | Build-time version stamp (set by Nix). |

## Observability

- **Metrics:** `GET /metrics` — Prometheus exposition (blocks processed, ingest/fetch
  latency histograms, best-tip height, tip age, synced flag, dangling branches, reconcile
  counts, blocks pruned, ingest/fetch failure counters, HTTP request histogram, DB-size
  gauges). Point Prometheus at `:8080/metrics`.
- **Health / summary:** `GET /healthz` (liveness), `GET /readyz` (readiness), `GET /health`
  and `GET /summary` (chain summary as JSON). See *Kubernetes probes* below.
- **Logs:** human-readable by default; set `MINA_LOG_FORMAT=json` for aggregation. Filter
  with `RUST_LOG`.

Ready-to-load **Prometheus alert rules + SLO recording rules** and an importable
**Grafana dashboard** are in [`ops/observability/`](../ops/observability/README.md), with
the full exported-metric reference. Design rationale and the metric list:
[`ops/OBSERVABILITY.md`](../ops/OBSERVABILITY.md).

## Kubernetes probes

Three endpoints, three different questions. Point each probe at the right one — pointing
all of them at the same endpoint is the usual cause of a pod that never goes `Ready`, or
one that restarts forever during its first boot.

| Endpoint | 200 when | Use for |
| --- | --- | --- |
| `GET /healthz` | the process is up and the store answers | **liveness** (and startup) |
| `GET /readyz` | the best tip is fresher than `MINA_READY_MAX_LAG_SECS` (default 600 s), or is the newest block of the block source, and the startup chain check is done | **readiness** |
| `GET /health` | a best tip exists; body carries `synced`, `tip_height`, `tip_age_seconds` | humans, dashboards |

`/healthz` is deliberately independent of sync state: an indexer that is catching up is
alive, and restarting it only throws away the work it has done.

### Skipped blocks

The indexer does not stop at a block it cannot apply. It logs the error
(`Error adding block` or `Error reconciling block`), counts it in
`mina_indexer_blocks_ingest_failed_total`, skips the block and ingests the others. It
also records the block in the database, and the `/readyz` body reports it:

```json
{
  "status": "degraded",
  "ready": true,
  "degraded": true,
  "chain_check": "done",
  "skipped_blocks": [
    {
      "height": 603120,
      "state_hash": "3N...",
      "reason": "apply_failed",
      "attempts": 4,
      "detail": "the error of the last attempt"
    }
  ],
  "skipped_blocks_total": 1
}
```

- The status code does not change: a degraded indexer at the tip still answers 200 and
  keeps serving. Monitor `degraded`, not only the code.
- `attempts` grows while the indexer retries the block. A block that a later attempt
  adds leaves the list.
- The list is kept in the database, so a restart does not clear it and nothing is
  dropped from it. `/readyz` shows the 100 lowest blocks; `skipped_blocks_total` counts
  them all.

**The chain check.** Each time the server starts, before it applies any block, it walks
the canonical chain from its lowest height to the best tip with point lookups. Each
canonical block names its parent, so a hole is recorded by the hash of the block that
is missing (`reason: "chain_check"`):

- a run of heights with no canonical block: the parent of the canonical block above it;
- a canonical block that the store does not hold;
- a canonical block whose parent is not the canonical block below it.

While the check runs, `/readyz` answers 503 with `status: "checking_chain"`. Each check
replaces the holes the last one found, so a hole that is filled leaves the list at the
next start. If the check stops with an error, `chain_check` is `failed` and `degraded`
is true: the chain is not known to be whole.

What a skipped block means depends on the block:

- A canonical block that was not stored: its children cannot connect, the tip stops at
  its height, and `/readyz` turns 503 (`catching_up`) once the tip is older than the lag
  budget. The indexer retries it on each reconcile pass, so a release that fixes the
  bug applies it with no other step.
- A block on a fork that lost: the canonical chain is not affected, and the block is
  missing from the store.
- A block that failed after it was stored: nothing retries it, and the data derived from
  it may be incomplete. Treat the database as suspect: restore the last snapshot or
  checkpoint and let the indexer catch up again.

In each case report the block: it is a bug in the indexer. The snapshot publisher does
not publish a database while `/readyz` reports `degraded`.

### The first boot is long — give it a startupProbe

A fresh instance decompresses the baked genesis ledger (and restores a snapshot, if
`MINA_SNAPSHOT_URL` is set) *before* the server binds the port. The server then fetches
and ingests its block backlog (see [Block fetching](#block-fetching)) before its best tip
is recent. Expect **tens of minutes** before `/readyz` turns 200. That is bootstrapping,
not a fault.

Two things keep it from looking like a fault:

- The image **holds port 8080 during the pre-server window** with a placeholder that
  answers `/healthz` 200 and everything else `503 {"status":"bootstrapping","phase":…,
  "blocks_on_disk":…}`. So probes get an answer with visible progress instead of
  `connection refused`. (`MINA_BOOTSTRAP_HEALTH_PORT=0` disables it.)
- A **`startupProbe`** tells Kubernetes the slow start is expected. While it runs, the
  liveness and readiness probes are suspended, so the pod reports `0/1 Running` without
  raising failure events or restart loops.

```yaml
startupProbe:            # suspends the other two until the first boot completes
  httpGet: { path: /healthz, port: 8080 }
  periodSeconds: 10
  failureThreshold: 360  # up to 60 min of first-boot bootstrap
livenessProbe:
  httpGet: { path: /healthz, port: 8080 }
  periodSeconds: 20
  failureThreshold: 3
readinessProbe:          # keeps a catching-up pod out of the Service
  httpGet: { path: /readyz, port: 8080 }
  periodSeconds: 10
  failureThreshold: 3
```

Without the `startupProbe`, the `livenessProbe` kills the container part-way through the
genesis decompression or snapshot restore, and the pod restarts forever, never finishing
the bootstrap.

Watch progress from outside the cluster-event view:

```bash
kubectl exec deploy/mina-indexer -- curl -s localhost:8080/readyz
# bootstrapping: {"status":"bootstrapping","ready":false,"phase":"restoring-snapshot","blocks_on_disk":0}
# ingesting:     {"status":"bootstrapping","ready":false}
# catching up:   {"status":"catching_up","ready":false,"tip_height":551204,"tip_age_seconds":41207,...}
# ready:         {"status":"ready","ready":true,"tip_height":560319,"tip_age_seconds":92,...}
```

### Readiness lag budget

`MINA_READY_MAX_LAG_SECS` (default 600) is how stale the tip may be and still count as
ready. A staler tip still counts when the indexer holds the newest block its block source
(`--block-source`) has, by a listing within the same budget: the network itself is not
producing blocks, and pulling the indexer would only make the Service fail every query.
The body reports `source_tip_height` and `caught_up_with_source`. Without a block source
only the tip's age counts: raise the budget if the network stalls longer than that.

## Checkpoints & recovery

> For the full disaster-recovery story — RTO/RPO, **off-host** scheduled backups
> ([`ops/dr/`](../ops/dr/)), restore procedures, and the failover playbook — see the
> [disaster-recovery runbook](disaster-recovery.md). Checkpoints below are the *on-host*
> (tight-RPO) layer; they do not survive losing the disk.

A speedb checkpoint dir is itself a complete, openable database. With `MINA_CHECKPOINT_DIR`
set, the indexer writes a consistent, hard-link-cheap checkpoint to `<dir>/latest` every
`MINA_CHECKPOINT_INTERVAL_SECS` (atomic tmp+rename, so `latest` is always complete).

**Recovery** is just making `latest` the active DB, via `--restore-from-checkpoint <dir>`:

- An **empty/absent** `--database-dir` is seeded from `<dir>/latest`, then opened normally.
- An **already-populated** `--database-dir` is opened as-is (it is usually newer than the
  checkpoint); pass `--restore-force` to discard it and restore from the checkpoint instead.
- Do **not** point `--database-dir` straight at `<dir>/latest` — the periodic writer
  replaces `latest` on each tick and would delete the running DB out from under itself.

The configless images set `MINA_CHECKPOINT_DIR=/data/checkpoints` and pass
`--restore-from-checkpoint /data/checkpoints` (no force): hourly checkpoints by default, and
a wiped or fresh-but-checkpointed `/data` self-heals on boot while a healthy DB is never
clobbered. For a corrupt-but-present DB, clear `/data/db` (or run once with `--restore-force`).

### Cold start from a published snapshot

Building a database from blocks takes time in proportion to the chain since its root, and
that grows every day. A snapshot makes a cold start one download plus a short catch-up.

- **Published snapshots:** o1Labs publishes one per network in the public bucket
  `gs://mina-indexer-snapshots` (no credentials needed to read):
  - `<network>/<network>-latest.tar` and `<network>-latest.manifest.json`: the newest one
    (`Cache-Control: no-cache`);
  - `<network>/<network>-<height>-<hash>-store-<version>.tar` and `.manifest.json`: each
    published one, immutable. The manifest gives its size, `sha256`, the `SNAPSHOT_MANIFEST`
    below and a restore command.
- **Publisher:** the images ship `snapshot-publish`, a loop to run as a sidecar next to the
  indexer (same pod, same `/data`). When the published `latest` is older than
  `MINA_SNAPSHOT_PUBLISH_INTERVAL_SECS` (default 7 days) and `/readyz` is 200, it takes an
  online snapshot over `/data/mi.sock`, checks that it belongs to the network's genesis and
  uploads it with `rclone` (`GOOGLE_APPLICATION_CREDENTIALS` = a service account key that can
  write the bucket; `MINA_SNAPSHOT_BUCKET` selects another bucket). It needs free space on
  `/data` of about the database size. A failure is logged and retried; the loop never exits.
  Keep the interval shorter than the block bucket's retention: a snapshot older than the
  oldest block still in the bucket leaves a gap that a cold start cannot fill.
  Outside Kubernetes, [`ops/dr/backup.sh`](../ops/dr/backup.sh) also wraps
  `mina-indexer database snapshot`.
- **Image:** `MINA_SNAPSHOT_URL` defaults to the network's published `latest` (set it to your
  own URL, or empty to disable). On first boot only (no `/data/db`), the entrypoint streams the download into
  `database restore --snapshot-file - --genesis-hash <network genesis>` — the archive and the
  database are never on disk together — then bulk-fetches blocks from `k = 290` below the
  snapshot's best tip.

Each snapshot carries a `SNAPSHOT_MANIFEST` (store version, genesis hash, best block height
and hash). `database restore` rejects, and removes what it unpacked from, a snapshot that:

- has another **store version** than the binary (the store needs a rebuild after a bump), or
- belongs to another **chain** than `--genesis-hash` (another network, or a chain from before
  a hardfork), or
- has **no manifest** (made before manifests existed, so it cannot be checked).

Any restore failure falls back to building the database from blocks, so a missing, stale or
wrong snapshot costs time, never correctness.

## Bounding block-dir growth

`--blocks-dir` is an **ingest staging cache**, not a serving store. Once a block is parsed
into the speedb DB it is never read from disk again — queries serve from the DB, and the
only on-disk re-reader (`reconcile_blocks_dir`) looks no deeper than `tip − k` (`k = 290`,
the transition-frontier depth). So block files older than the frontier are dead weight, and
on a tip-following node `--blocks-dir` otherwise grows without bound.

`--blocks-retention-length <N>` caps it: on each fetch/reconcile cycle the indexer deletes
ingested block files below `tip − N`. It is **off by default** (every block is kept). When
set:

- The window is **floored at `k = 290`** — a smaller `N` is silently raised to `k`, so the
  blocks reconcile depends on are never deleted.
- Pruning is **safe and lossless for queries**: the data is already in the DB. The DB
  (`--database-dir`) is the durable index and is never touched by this.
- Deletions are counted by the `mina_indexer_blocks_pruned_total` metric and logged
  (`Pruned N … block file(s) below height H (… MiB freed)`).

The configless images enable it by default at **1000 blocks**
(`MINA_BLOCKS_RETENTION_LENGTH=1000`); set `MINA_BLOCKS_RETENTION_LENGTH=0` to disable and
retain every fetched block. This keeps `/data/blocks` bounded to a small recent window
instead of the full chain.

> The older `database snapshot` / `database restore` subcommands are the **tarred** form of
> the same checkpoint (a single archive file + version stamp), for manual backup/transfer.
> The periodic checkpoint is the raw, untarred form, kept raw so hourly writes stay cheap.

## Trustless verification (opt-in)

`--verify-block-exe <exe>` makes the indexer gate every live-ingested block on an external
verifier: it runs `exe <network> <block-file>` and ingests only on exit 0 (unreachable
verifier or non-zero exit ⇒ block rejected, fail-closed). Paired with a SNARK-proof
verifier sidecar, the indexer trusts *math* rather than whoever served the block. The
configless images bake a `verify-block` shim ([`ops/verify-block.sh`](../ops/verify-block.sh),
which posts the block to `VERIFY_ENDPOINT`, default `http://mina-verifier:8090/verify`) but
do **not** enable it by default.

## Public deployment (reverse proxy)

The indexer serves plain **HTTP on `:8080`** and has no built-in TLS or auth. For
any public/multi-tenant deployment, run it behind a reverse proxy that terminates
TLS and enforces authentication and edge rate limiting. Reference nginx and Caddy
configs (TLS + auth + rate-limit + body cap, with `/metrics` blocked) are in
[`ops/reverse-proxy/`](../ops/reverse-proxy/README.md).

Turn on the app-level guards too (they're defense-in-depth alongside the proxy):
`--web-cors-allowed-origins`, `--web-request-timeout-secs`, `--web-max-body-bytes`,
`--web-rate-limit-per-second` / `--web-rate-limit-burst`, and the `--graphql-*`
depth/complexity/timeout limits. See the CLI flag reference above.

## Querying

```bash
curl -s localhost:8080/summary | jq
curl -s localhost:8080/health

curl -s -X POST localhost:8080/graphql -H 'content-type: application/json' \
  -d '{"query":"{ blocks(query:{blockHeight:260846}, limit:1){ blockHeight stateHash } }"}'
```

GraphiQL is served at `http://localhost:8080/graphql` in a browser.
