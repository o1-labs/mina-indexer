#!/usr/bin/env python3
"""
Soak test: run mina-indexer for hours and record its memory over time.

A leak shows up as memory that keeps growing while the indexer does the same
work. The script starts the indexer on a database (an existing one, or one it
restores from a published snapshot), lets it catch up and follow the chain,
and every `--interval` samples:

- the process's resident memory (from /proc) and its peak;
- the indexer's own gauges from /metrics: best tip height, blocks processed,
  dangling branches, speedb block cache and table readers, open files.

With `--query-load` it also sends a fixed set of GraphQL queries each sample,
so the query path is exercised too.

At the end it stops the indexer, writes every sample to `samples.csv` in the
work dir, and prints a summary. The verdict leaves out the catch-up, whose
memory grows with the work, and the warm-up that follows: it uses the samples
from `--warmup` after the indexer first reports it is synced, and takes a
least-squares slope of resident memory in MB per hour. Above `--max-growth`
it exits 1; if the indexer never catches up, or too few samples remain, it
exits 2.

    ops/bench/soak.py --network devnet \\
        --snapshot-url https://storage.googleapis.com/mina-indexer-snapshots/devnet/devnet-latest.tar \\
        --work-dir /tmp/soak --duration 6h

Stdlib only; Linux only (reads /proc).
"""
import argparse
import csv
import json
import os
import re
import signal
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

NETWORKS = {
    "devnet": "3NLT7n4LiVo6U4LXr9BjCEp9712fP61uXkRC6hnRnB682A8f4HrJ",
    "mainnet": "3NLntCRR9RvjtzP24Q1dRvdhmpjiPvfKGaJmAZuJgYoqGpevqDR7",
}

# gauge name in /metrics -> CSV column
METRICS = {
    "mina_indexer_best_tip_height": "tip_height",
    "mina_indexer_blocks_processed_total": "blocks_processed",
    "mina_indexer_synced": "synced",
    "mina_indexer_dangling_branches": "dangling_branches",
    "mina_indexer_db_block_cache_bytes": "block_cache_bytes",
    "mina_indexer_db_table_readers_bytes": "table_readers_bytes",
    "mina_indexer_process_open_fds": "open_fds",
}

COLUMNS = ["seconds", "rss_bytes", "rss_peak_bytes", *METRICS.values(), "query_errors"]

# Read-only queries an explorer sends; kept bounded so each is cheap.
QUERIES = [
    "{ blocks(limit: 100, sortBy: BLOCKHEIGHT_DESC) { blockHeight stateHash } }",
    "{ transactions(limit: 100, sortBy: BLOCKHEIGHT_DESC) { hash blockHeight } }",
    "{ snarks(limit: 100, sortBy: BLOCKHEIGHT_DESC) { blockHeight prover } }",
    "{ internalCommands(limit: 100, sortBy: BLOCK_HEIGHT_DESC) { blockHeight type } }",
]


def duration(text):
    """'90s', '30m', '6h' or plain seconds -> seconds"""
    m = re.fullmatch(r"(\d+)([smh]?)", text)
    if not m:
        raise argparse.ArgumentTypeError(f"not a duration: {text}")
    return int(m.group(1)) * {"": 1, "s": 1, "m": 60, "h": 3600}[m.group(2)]


def proc_memory(pid):
    """(resident, peak resident) bytes of the process, from /proc"""
    values = {}
    for line in Path(f"/proc/{pid}/status").read_text().splitlines():
        key, _, rest = line.partition(":")
        if key in ("VmRSS", "VmHWM"):
            values[key] = int(rest.split()[0]) * 1024
    return values.get("VmRSS", 0), values.get("VmHWM", 0)


def scrape(base):
    """The gauges we track from /metrics; missing ones are left out"""
    try:
        with urllib.request.urlopen(f"{base}/metrics", timeout=10) as resp:
            text = resp.read().decode()
    except OSError:
        return {}
    found = {}
    for line in text.splitlines():
        name, _, value = line.partition(" ")
        if name in METRICS:
            number = float(value)
            found[METRICS[name]] = int(number) if number.is_integer() else number
    return found


def query_load(base):
    """Sends each query once; returns how many failed"""
    errors = 0
    for query in QUERIES:
        req = urllib.request.Request(
            f"{base}/graphql",
            data=json.dumps({"query": query}).encode(),
            headers={"Content-Type": "application/json"},
        )
        try:
            with urllib.request.urlopen(req, timeout=60) as resp:
                if json.load(resp).get("errors"):
                    errors += 1
        except OSError:
            errors += 1
    return errors


def slope_mb_per_hour(samples):
    """Least-squares slope of resident memory over time"""
    xs = [s["seconds"] / 3600 for s in samples]
    ys = [s["rss_bytes"] / 2**20 for s in samples]
    n = len(xs)
    mean_x, mean_y = sum(xs) / n, sum(ys) / n
    var = sum((x - mean_x) ** 2 for x in xs)
    if var == 0:
        return 0.0
    return sum((x - mean_x) * (y - mean_y) for x, y in zip(xs, ys)) / var


def restore(args, db):
    print(f"restoring {args.snapshot_url} into {db}", file=sys.stderr)
    curl = subprocess.Popen(
        ["curl", "-fsSL", "--retry", "5", args.snapshot_url], stdout=subprocess.PIPE
    )
    subprocess.run(
        [args.indexer, "database", "restore", "--snapshot-file", "-",
         "--restore-dir", str(db), "--genesis-hash", NETWORKS[args.network]],
        stdin=curl.stdout, check=True,
    )
    curl.stdout.close()
    if curl.wait() != 0:
        sys.exit("snapshot download failed")


def start(args, work, db):
    command = [
        args.indexer, "--socket", str(work / "mi.sock"), "server", "start",
        "--network", args.network,
        "--genesis-hash", NETWORKS[args.network],
        "--database-dir", str(db),
        "--blocks-dir", str(work / "blocks"),
        "--block-source", args.block_source,
        "--blocks-retention-length", "1000",
        "--web-port", str(args.port),
    ]
    if args.genesis_ledger:
        command += ["--genesis-ledger", args.genesis_ledger]
    (work / "blocks").mkdir(exist_ok=True)
    log = open(work / "indexer.log", "ab")
    print(" ".join(command), file=sys.stderr)
    return subprocess.Popen(command, stdout=log, stderr=subprocess.STDOUT)


def stop(indexer):
    if indexer.poll() is not None:
        return
    indexer.send_signal(signal.SIGTERM)
    try:
        indexer.wait(timeout=300)
    except subprocess.TimeoutExpired:
        indexer.kill()
        indexer.wait()


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--indexer", default="mina-indexer", help="the mina-indexer binary")
    p.add_argument("--network", choices=NETWORKS, required=True)
    p.add_argument("--work-dir", required=True, type=Path, help="blocks, socket, log and samples.csv")
    src = p.add_mutually_exclusive_group(required=True)
    src.add_argument("--database-dir", type=Path, help="run on this database (it is written to)")
    src.add_argument("--snapshot-url", help="restore this snapshot into <work-dir>/db first")
    p.add_argument("--genesis-ledger", help="passed through to the indexer")
    p.add_argument("--block-source", default="gs://mina_network_block_data")
    p.add_argument("--port", type=int, default=18080)
    p.add_argument("--duration", type=duration, default="6h")
    p.add_argument("--interval", type=duration, default="60s")
    p.add_argument(
        "--warmup", type=duration, default="30m",
        help="left out of the verdict, counted from when the indexer is first synced",
    )
    p.add_argument("--max-growth", type=float, default=50.0, help="MB per hour after warm-up")
    p.add_argument("--query-load", action="store_true", help="send GraphQL queries each sample")
    args = p.parse_args()

    if args.warmup >= args.duration:
        p.error("--warmup must be shorter than --duration")

    work = args.work_dir.resolve()
    work.mkdir(parents=True, exist_ok=True)
    db = args.database_dir.resolve() if args.database_dir else work / "db"
    if args.snapshot_url and not db.exists():
        restore(args, db)

    base = f"http://127.0.0.1:{args.port}"
    indexer = start(args, work, db)
    samples = []
    began = time.monotonic()
    stopped = False

    def interrupt(*_):
        nonlocal stopped
        stopped = True

    signal.signal(signal.SIGINT, interrupt)
    signal.signal(signal.SIGTERM, interrupt)

    with open(work / "samples.csv", "w", newline="") as out:
        writer = csv.DictWriter(out, fieldnames=COLUMNS)
        writer.writeheader()
        try:
            while not stopped and time.monotonic() - began < args.duration:
                time.sleep(args.interval)
                if indexer.poll() is not None:
                    print(f"the indexer exited with {indexer.returncode}; see {work / 'indexer.log'}",
                          file=sys.stderr)
                    sys.exit(2)
                rss, peak = proc_memory(indexer.pid)
                sample = {
                    "seconds": round(time.monotonic() - began),
                    "rss_bytes": rss,
                    "rss_peak_bytes": peak,
                    **scrape(base),
                    "query_errors": query_load(base) if args.query_load else "",
                }
                samples.append(sample)
                writer.writerow(sample)
                out.flush()
                print(
                    f"{sample['seconds']:>7}s  rss {rss / 2**20:8.0f} MB  "
                    f"tip {sample.get('tip_height', '?')}  "
                    f"dangling {sample.get('dangling_branches', '?')}",
                    file=sys.stderr,
                )
        finally:
            stop(indexer)

    caught_up = next((s["seconds"] for s in samples if s.get("synced") == 1), None)
    if caught_up is None:
        print("the indexer never caught up with the chain; no verdict", file=sys.stderr)
        sys.exit(2)
    settled = [s for s in samples if s["seconds"] >= caught_up + args.warmup]
    if len(settled) < 2:
        print("too few samples after catch-up and warm-up for a verdict", file=sys.stderr)
        sys.exit(2)

    growth = slope_mb_per_hour(settled)
    first, last = samples[0], samples[-1]
    summary = {
        "samples": len(samples),
        "hours": round(last["seconds"] / 3600, 2),
        "caught_up_at_seconds": caught_up,
        "rss_first_mb": round(first["rss_bytes"] / 2**20),
        "rss_last_mb": round(last["rss_bytes"] / 2**20),
        "rss_peak_mb": round(max(s["rss_peak_bytes"] for s in samples) / 2**20),
        "growth_mb_per_hour_after_warmup": round(growth, 1),
        "max_growth_mb_per_hour": args.max_growth,
        "tip_first": first.get("tip_height"),
        "tip_last": last.get("tip_height"),
        "dangling_max": max((s.get("dangling_branches", 0) for s in samples), default=None),
        "query_errors": sum(s["query_errors"] or 0 for s in samples) if args.query_load else None,
    }
    print(json.dumps(summary, indent=2))
    sys.exit(1 if growth > args.max_growth else 0)


if __name__ == "__main__":
    main()
