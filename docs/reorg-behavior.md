# Reorg behavior & query finality

What the indexer does when the chain reorganizes, how deep a reorg can reach,
and — the practical upshot — **which query results are final and which are
provisional**. For how the canonical chain is first discovered at build time see
[`canonical-chain-discovery.md`](canonical-chain-discovery.md).

## The witness tree

The indexer keeps recent chain history in an in-memory **witness tree**: a tree of
blocks rooted at the *witness root*, with one or more branches toward the tip.
Competing branches (two blocks at the same height) coexist in the tree until one
wins. The tree spans at most the **transition frontier depth `k` = 290** blocks
(`MAINNET_TRANSITION_FRONTIER_K`); everything older is committed to the speedb
store and dropped from the tree.

The **best tip** is the leaf of the best branch. A **reorg** is the best tip
moving from one branch to another — which re-labels the canonicity of the blocks
between the old and new tips.

## How the best chain is chosen

Best-tip selection follows Mina's consensus `selectLongerChain`
([spec §6.2](https://github.com/MinaProtocol/mina/tree/develop/docs/specs/consensus#62-select-chain)),
implemented in `Block::cmp` (`block/mod.rs`). Given two candidate tips, the winner
is decided in order by:

1. **Hardfork era** — a post-hardfork (V2) block always beats a pre-hardfork (V1) one.
2. **Chain length** — longer wins.
3. **Last VRF output hash** — higher `hash_last_vrf_output` wins.
4. **State hash** — higher `state_hash` wins (final deterministic tiebreak).

A new block triggers a reorg only when it (or the branch it extends) is *better*
than the current best tip by this ordering — most commonly by being longer.

## Finality (which answers can still change)

Two things are easy to confuse:

- **`canonical`** (the block field and the `canonical` query filter) says that the
  block is on the indexer's **current best chain**. It is `true` for every block of
  that chain, the best tip included. On each best tip change the store unapplies the
  blocks of the old branch and applies those of the new one, back to their common
  ancestor, so a reorg flips the flag. It is not a finality signal.
- A block is **final** when it has left the transition frontier: it is **k = 290**
  blocks below the best tip. `networkState` gives that height:

  ```graphql
  { networkState { maxBlockHeight { canonicalMaxBlockHeight pendingMaxBlockHeight } } }
  ```

  `pendingMaxBlockHeight` is the best tip. `canonicalMaxBlockHeight` is the highest
  final block: `best tip − 290`, and never below the network's genesis (or fork root)
  block. The archive-node-api defines the two heights the same way.

Measured as depth below the best tip (`d = pendingMaxBlockHeight − block height`):

| Zone | Depth | `canonical` | Can a reorg change it? |
|---|---|---|---|
| **Frontier** | `d < 290` | `true` on the best chain (the tip included), `false` on a fork that lost | **Yes.** It is routine near the tip and less likely with each block of depth. |
| **Final** | `d ≥ 290` | fixed | **No.** No reorg reaches below the transition frontier. |

`--canonical-threshold` (default 10, `MAINNET_CANONICAL_THRESHOLD`) is internal to the
witness tree: for example, the tree is rooted that many blocks below the best tip after
a restart. It does not change what the `canonical` field returns, and it is not a
finality depth.

## What an operator observes during a reorg

- The **`canonical` flag of a recent block can flip** between `true` and `false`: the
  block was on the best chain and a competing branch won, or the reverse. This can
  happen to any block above `canonicalMaxBlockHeight`.
- `mina_indexer_dangling_branches` (Prometheus) is **> 0** while disconnected /
  competing branches exist in the tree; a persistently high value can mean missing
  parents rather than a benign reorg (see the alert in [`ops/observability/`](../ops/observability/README.md)).
- `mina_indexer_best_tip_height` can briefly **stall or step back** at the moment
  the tip switches branches, then resume.
- Nothing at depth `≥ 290` ever changes.

## Guidance for consumers (wallets / L2s / explorers)

- **Do not read `canonical: true` as "final".** The best tip has it too.
- **For finality, compare heights.** A block or transaction is final when its block has
  `canonical: true` and a height at or below `canonicalMaxBlockHeight`.
- **For a faster, weaker confirmation, choose a depth.** Require `canonical: true` and
  a height at or below `pendingMaxBlockHeight − N`, and read the flag again later:
  until the block is final, a reorg can still flip it. How deep is deep enough is the
  consumer's risk decision. The indexer does not make it.
- The indexer never rewrites final history (`d ≥ 290`), so anything read from that zone
  is stable across restarts and reorgs.

## Deep-reorg safety & testing

- A reorg of any depth inside the frontier (up to `k = 290`) is representable in
  the tree, though a deep one is not expected on mainnet; a reorg deeper than `k` is
  **not representable** — those blocks are already committed. If upstream ever produced
  such a fork, recovery is a re-index (see [`disaster-recovery.md`](disaster-recovery.md)),
  not an in-place rewrite.
- The branch/best-tip machinery is exercised by the witness-tree suites under
  `rust/tests/state/` (`dangling_branches/`, `root_branch/`), which build competing
  branches and assert tree extension, merging, and pruning.
