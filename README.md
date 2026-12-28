# The Mina Indexer

Constructs and serves indices of the Mina blockchain via GraphQL.

[![Tests](https://github.com/o1-labs/mina-indexer/actions/workflows/test.yml/badge.svg)](https://github.com/o1-labs/mina-indexer/actions/workflows/test.yml)
![LICENCE Badge](https://img.shields.io/badge/license-APACHE-blue.svg)

The Mina Indexer uses precomputed blocks (logged by a Mina node) as the source
of truth for the blockchain. It ingests them into a [speedb](https://github.com/speedb-io/speedb)
store, tracks recent chain history in a witness tree, computes canonicity and
ledgers, and serves **GraphQL** + **REST** (default `:8080`).

This is the o1-labs fork of the Granola Mina Indexer, the indexer behind
[MinaSearch](https://minasearch.com).

## Public devnet endpoint

o1-labs runs a devnet instance at **<https://devnet-indexer.gcp.o1test.net>**, with
GraphiQL at [`/graphql`](https://devnet-indexer.gcp.o1test.net/graphql). Start with
[docs/getting-started.md](docs/getting-started.md).

- Devnet only. There is no public mainnet instance; run the mainnet image yourself
  (below).
- Best effort, no uptime guarantee. An upgrade that changes the store format restores
  the database from a snapshot, so the endpoint can be briefly unready.
- Limits per client IP: 20 requests a second (bursts up to 60), 300 a minute, 10 open
  connections, and 120 seconds per request. Above them the endpoint answers 503.
- For anything you depend on, run your own instance. Releases and their images are on
  the [releases page](https://github.com/o1-labs/mina-indexer/releases).
- Bugs and questions: [GitHub issues](https://github.com/o1-labs/mina-indexer/issues).

## Documentation

- **[docs/operating.md](docs/operating.md)** — run, configure (full CLI + environment
  reference), observe, and recover an instance.
- **[ops/README.md](ops/README.md)** — turnkey per-network configless OCI images
  (mainnet / devnet): `docker run` with zero flags.
- **[ops/OBSERVABILITY.md](ops/OBSERVABILITY.md)** — Prometheus `/metrics`, structured JSON
  logging, periodic speedb checkpoints + recovery.
- **[docs/README.md](docs/README.md)** — full index, including design deep-dives.
- **[CLAUDE.md](CLAUDE.md)** — architecture & build notes for contributors and coding agents.

## Quick start (container)

```bash
docker run -d --name indexer -p 8080:8080 \
  -v indexer-mainnet:/data \
  ghcr.io/o1-labs/mina-indexer:<tag>-mainnet
curl -s localhost:8080/summary | jq
```

No flags or mounts are required — the image knows its network, genesis, and block source,
and follows the chain tip. See [ops/README.md](ops/README.md) for the devnet image.

## Development Prerequisites

1. Install [Nix](https://determinate.systems/nix-installer/).
2. Install and configure [Direnv](https://direnv.net).

## Execution Environment

Set `ulimit -n` (max open files) to 4096 or more.

## Building the Project

Run `rake check` to check for errors. See also the output of `rake` for other
options.

## Storage

The default storage location is on `/mnt` because the testing code may download
large volumes of test data, and placing on `/mnt` gives an opportunity to use
different storage volumes from one's build directory.

Set the `VOLUMES_DIR` environment variable if you want to replace `/mnt` with
another path.

## Testing

### Unit Tests

Execute [unit tests](/rust/tests) to validate code functionality with:

```bash
rake test
```

### Regression Tests

To quickly perform regression tests, which check for new bugs in existing
features after updates, use:

```bash
rake dev
```

To perform the test battery that the CI runs, use:

```bash
rake test
rake test_system
```

## Deployment

`rake deploy:local_prod` uses the Nix-based release binary

## Generating OCI Images With Nix

Note: This requires [the Docker Engine](https://docs.docker.com/engine/install/) to be installed.

Building the OCI (Docker) image from Nix must happen from an `x86-64-linux`
machine.

Issue the following command to build the image and load it into Docker:

```bash
rake build:oci_image
```

## License

Copyright 2022-2025 Granola Systems Inc.

This software is [licensed](LICENSE) under the Apache License, Version 2.0.
