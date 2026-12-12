#!/usr/bin/env python3
"""
End-to-end ledger fidelity check (issue #19, WS2 — PCB-driven correctness).

Treats the precomputed-block set as the oracle. Every V2 (post-hardfork) block
states the post-block state of each account it touched in `accounts_accessed`
-- an exact, height-matched ground truth that needs no archive node. This walks
the indexer's own canonical chain, builds that oracle, and asserts the indexer's
`stagedLedgerAccounts` agree on the balance, nonce and delegate of every account
of every token.

Usage:
    ops/fidelity-check.py --blocks-dir DIR [--gql URL] [--network NET]
                          [--margin N] [--block-source URL --window N]
                          [--report FILE] [--verbose]

Exit status: 0 if every account agrees, 1 if any account disagrees or is
missing, 2 if the check could not run (no blocks, incomplete window, block
source unreachable). An unreachable indexer is a failure, not a 2.

With `--block-source` the blocks are downloaded first, so the check needs only
a reachable indexer: the `--window` canonical blocks at and below the compared
height (and the blocks above it up to the tip) are fetched from a public bucket
into `--blocks-dir`. This is how the scheduled check of a deployed indexer runs.

Notes:
  - Compare below the moving tip (`--margin`, default 40): during an in-progress
    sync the near-tip canonical chain is still settling, which produces spurious
    mismatches on both the indexer and oracle side.
  - V2/hardfork networks only. V1 (pre-hardfork mainnet) blocks carry no
    `accounts_accessed`, so there is no oracle to check against.
  - Only accounts touched by the blocks on disk are checked. An account that no
    block in the window touched is not covered.
"""
import argparse
import concurrent.futures
import datetime
import glob
import gzip
import json
import os
import shutil
import sys
import urllib.parse
import urllib.request

FIELDS = ("balance", "nonce", "delegate")
MAX_REPORTED_MISMATCHES = 200


def load_block(path):
    """Load a precomputed block, tolerating gzip and non-utf8 bytes."""
    with open(path, "rb") as fh:
        raw = fh.read()
    if raw[:2] == b"\x1f\x8b":
        raw = gzip.decompress(raw)
    return json.loads(raw.decode("utf-8", errors="replace"))


def get_json(url):
    with urllib.request.urlopen(url, timeout=60) as r:
        return json.loads(r.read())


def gql(url, query):
    req = urllib.request.Request(
        url,
        data=json.dumps({"query": query}).encode(),
        headers={"Content-Type": "application/json"},
    )
    with urllib.request.urlopen(req, timeout=60) as r:
        out = json.loads(r.read())
    if out.get("errors"):
        raise RuntimeError(f"GraphQL error: {json.dumps(out['errors'])[:500]}")
    return out


def parse_block_name(name, network):
    """(height, state hash) of a `<network>-<height>-<hash>.json` file name."""
    if not name.endswith(".json"):
        return None
    parts = name[:-5].split("-", 2)
    if len(parts) != 3 or parts[0] != network or not parts[1].isdigit():
        return None
    return int(parts[1]), parts[2]


def build_hash_index(blocks_dir, network):
    """hash -> filepath for every `<network>-<height>-<hash>.json` on disk."""
    idx = {}
    for f in glob.glob(os.path.join(blocks_dir, f"{network}-*.json")):
        parsed = parse_block_name(os.path.basename(f), network)
        if parsed:
            idx[parsed[1]] = f
    return idx


def best_tip(url):
    q = (
        "{ blocks(limit:1, sortBy: BLOCKHEIGHT_DESC, query:{canonical:true})"
        " { stateHash blockHeight } }"
    )
    b = gql(url, q)["data"]["blocks"][0]
    return b["stateHash"], b["blockHeight"]


def canonical_hash_at(url, height):
    q = "{ blocks(limit:1, query:{canonical:true, blockHeight:%d}) { stateHash } }" % height
    blocks = gql(url, q)["data"]["blocks"]
    return blocks[0]["stateHash"] if blocks else None


def indexer_version(url):
    data = gql(url, "{ version dbVersion }")["data"]
    return data["version"], data["dbVersion"]


def list_source(source, prefix):
    """Object names under `prefix` in a public GCS bucket (`gs://<bucket>`)."""
    bucket = urllib.parse.quote(source[len("gs://") :].strip("/"), safe="")
    names, page = [], None
    while True:
        url = (
            f"https://storage.googleapis.com/storage/v1/b/{bucket}/o"
            f"?prefix={urllib.parse.quote(prefix)}&fields=items(name),nextPageToken"
        )
        if page:
            url += "&pageToken=" + urllib.parse.quote(page)
        out = get_json(url)
        names += [item["name"] for item in out.get("items", [])]
        page = out.get("nextPageToken")
        if not page:
            return names


def download(source, name, blocks_dir):
    path = os.path.join(blocks_dir, name)
    if not os.path.exists(path):
        bucket = source[len("gs://") :].strip("/")
        url = f"https://storage.googleapis.com/{bucket}/{urllib.parse.quote(name)}"
        tmp = path + ".part"
        with urllib.request.urlopen(url, timeout=60) as r, open(tmp, "wb") as fh:
            shutil.copyfileobj(r, fh)
        os.rename(tmp, path)


def fetch_blocks(source, network, low, high, blocks_dir, workers=16):
    """Download every block file with a height in [low, high] (all forks)."""
    if not source.startswith("gs://"):
        raise SystemExit(f"unsupported --block-source {source} (expected gs://<bucket>)")
    os.makedirs(blocks_dir, exist_ok=True)
    names = []
    # one listing per hundred heights: the prefix is the height without its last two digits
    for hundred in range(low // 100, high // 100 + 1):
        for name in list_source(source, f"{network}-{hundred}"):
            parsed = parse_block_name(name, network)
            if parsed and low <= parsed[0] <= high:
                names.append(name)
    with concurrent.futures.ThreadPoolExecutor(workers) as pool:
        list(pool.map(lambda name: download(source, name, blocks_dir), names))
    return len(names)


def canonical_chain(tip_hash, hash_idx):
    """Ascending list of canonical block files, tip -> genesis via parent links."""
    chain, h = [], tip_hash
    while h in hash_idx:
        d = load_block(hash_idx[h])["data"]
        chain.append(hash_idx[h])
        h = d["protocol_state"]["previous_state_hash"]
    chain.reverse()
    return chain


def build_oracle(files):
    """(pk, token) -> last stated account state along the canonical chain."""
    oracle = {}
    for f in files:
        d = load_block(f)["data"]
        for _idx, acct in d.get("accounts_accessed", []):
            pk = acct["public_key"]
            oracle[(pk, acct["token_id"])] = {
                "balance": int(acct["balance"]),
                "nonce": int(acct["nonce"]),
                # an account without a delegate is served as delegating to itself
                "delegate": acct.get("delegate") or pk,
            }
    return oracle


def indexer_accounts(url, keys, height):
    """(pk, token) -> account state at `height`, or None; one request for all `keys`."""
    q = "{ %s }" % " ".join(
        'a%d: stagedLedgerAccounts(query:{publicKey:"%s", token:"%s", blockchain_length:%d})'
        " { balance_nano nonce delegate }" % (i, pk, token, height)
        for i, (pk, token) in enumerate(keys)
    )
    data = gql(url, q)["data"]
    out = {}
    for i, key in enumerate(keys):
        rows = data.get(f"a{i}")
        out[key] = (
            {
                "balance": int(rows[0]["balance_nano"]),
                "nonce": int(rows[0]["nonce"]),
                "delegate": rows[0]["delegate"],
            }
            if rows
            else None
        )
    return out


def file_height(f):
    return int(os.path.basename(f).split("-", 2)[1])


def main():
    ap = argparse.ArgumentParser(description="Indexer ledger fidelity check (#19 WS2)")
    ap.add_argument("--blocks-dir", required=True, help="dir of precomputed block JSON")
    ap.add_argument("--gql", default="http://localhost:8080/graphql")
    ap.add_argument("--network", default="mainnet", help="block filename prefix")
    ap.add_argument("--margin", type=int, default=40, help="compare at tip - margin")
    ap.add_argument(
        "--block-source",
        help="download the blocks to check from this public bucket (gs://<bucket>) first",
    )
    ap.add_argument(
        "--window",
        type=int,
        default=1000,
        help="with --block-source: canonical blocks to check, ending at tip - margin",
    )
    ap.add_argument("--batch", type=int, default=25, help="accounts per GraphQL request")
    ap.add_argument("--report", help="write a JSON report of the check to this file")
    ap.add_argument("--verbose", action="store_true")
    args = ap.parse_args()

    tip_hash, tip_h = best_tip(args.gql)
    target_h = tip_h - args.margin
    low_h = None
    if args.block_source:
        low_h = target_h - args.window + 1
        try:
            n = fetch_blocks(args.block_source, args.network, low_h, tip_h, args.blocks_dir)
        except OSError as e:
            # the block source is a dependency of the check, not the service under test
            print(f"could not fetch blocks from {args.block_source}: {e}", file=sys.stderr)
            return 2
        print(f"fetched {n} block files for heights {low_h}..{tip_h} from {args.block_source}")

    hash_idx = build_hash_index(args.blocks_dir, args.network)
    if not hash_idx:
        print(f"no {args.network}-*.json blocks in {args.blocks_dir}", file=sys.stderr)
        return 2

    files = [f for f in canonical_chain(tip_hash, hash_idx) if file_height(f) <= target_h]
    if low_h is not None:
        files = [f for f in files if file_height(f) >= low_h]
        if len(files) != args.window:
            print(
                f"incomplete window: {len(files)} of {args.window} canonical blocks "
                f"for heights {low_h}..{target_h} (tip {tip_h} moved, or blocks missing "
                f"from {args.block_source})",
                file=sys.stderr,
            )
            return 2

    # the indexer must name the same canonical block at the compared height as the
    # chain walked from its tip
    target_hash = parse_block_name(os.path.basename(files[-1]), args.network)[1] if files else None
    served_hash = canonical_hash_at(args.gql, target_h)
    chain_ok = bool(files) and file_height(files[-1]) == target_h and served_hash == target_hash

    oracle = build_oracle(files)
    tokens = {token for _pk, token in oracle}
    print(
        f"tip {tip_h}; comparing at settled height {target_h} "
        f"({len(files)} canonical blocks, {len(oracle)} accounts, {len(tokens)} tokens)"
    )
    if not chain_ok:
        print(
            f"  canonical block at {target_h}: indexer serves {served_hash}, "
            f"the chain walked from its tip has {target_hash}"
        )

    ok = missing = 0
    wrong = dict.fromkeys(FIELDS, 0)
    mismatches = []
    keys = sorted(oracle)
    for start in range(0, len(keys), args.batch):
        batch = keys[start : start + args.batch]
        served = indexer_accounts(args.gql, batch, target_h)
        for key in batch:
            want, got = oracle[key], served[key]
            if got is None:
                missing += 1
                fields = ["missing"]
            else:
                fields = [f for f in FIELDS if got[f] != want[f]]
                for f in fields:
                    wrong[f] += 1
            if fields:
                mismatches.append(
                    {"public_key": key[0], "token": key[1], "fields": fields, "want": want, "got": got}
                )
            else:
                ok += 1

    total = len(keys)
    num_wrong = len(mismatches) - missing
    detail = ", ".join(f"{wrong[f]} {f}" for f in FIELDS)
    print(f"RESULT: {ok}/{total} exact ({num_wrong} wrong: {detail}; {missing} missing)")
    if args.verbose or mismatches:
        for m in mismatches[:50]:
            print(
                f"  {m['public_key']} token={m['token']} {','.join(m['fields'])}"
                f" want={json.dumps(m['want'])} got={json.dumps(m['got'])}"
            )

    passed = chain_ok and not mismatches
    if args.report:
        version, db_version = indexer_version(args.gql)
        report = {
            "ok": passed,
            "checked_at": datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds"),
            "network": args.network,
            "indexer": args.gql,
            "indexer_version": version,
            "db_version": db_version,
            "tip_height": tip_h,
            "compared_height": target_h,
            "compared_state_hash": target_hash,
            "canonical_chain_agrees": chain_ok,
            "lowest_height": file_height(files[0]) if files else None,
            "canonical_blocks": len(files),
            "accounts": total,
            "tokens": len(tokens),
            "exact": ok,
            "missing": missing,
            "wrong": wrong,
            "mismatches": mismatches[:MAX_REPORTED_MISMATCHES],
        }
        with open(args.report, "w") as fh:
            json.dump(report, fh, indent=2)
            fh.write("\n")

    return 0 if passed else 1


if __name__ == "__main__":
    sys.exit(main())
