# Status page

A public page for the devnet indexer that shows:

- the live state of the indexer (`/readyz`, `/summary`, GraphQL `version`);
- the results of the daily checks;
- the roadmap;
- the latest releases.

It is static: `index.html`, `style.css` and `app.js`, with no build step and no
dependencies. nginx serves it, and every number on it is read in the visitor's
browser.

## Files

| File | What it holds |
|---|---|
| `data/config.json` | The network, the indexer's URL, the checks to show and the footer links |
| `data/roadmap.json` | The roadmap: done, in progress, next. Change `updated` when you change it |
| `nginx.conf.template` | The server; `/checks/` proxies to `CHECKS_URL` |
| `Dockerfile` | The image (`nginx-unprivileged`, uid 101, port 8080) |

## Local preview

```sh
docker build -t mina-indexer-status:dev status/
docker run --rm -p 127.0.0.1:8090:8080 mina-indexer-status:dev
# open http://127.0.0.1:8090/
```

The live data comes from the public devnet indexer. The checks show "No result yet"
until `CHECKS_URL` has results. To preview them, serve a directory of result files
and point `CHECKS_URL` at it:

```sh
python3 -m http.server 8091 --directory /path/to/results &
docker run --rm -p 127.0.0.1:8090:8080 --add-host=host.docker.internal:host-gateway \
  -e CHECKS_URL=http://host.docker.internal:8091/ mina-indexer-status:dev
```

## Check results

The daily checks run in
[o1-labs/devnet-integration-tests](https://github.com/o1-labs/devnet-integration-tests),
which is private. Each check also writes its result to a public bucket prefix, by
default `gs://mina-indexer-status/devnet/<check>.json`. The page reads it under
`/checks/<check>.json` (nginx proxies to `CHECKS_URL`), so the bucket needs no CORS
setting.

The checks are `parity`, `account`, `ledger` and `memory` (the `id`s in
`data/config.json`). A result file is:

```json
{
  "check": "ledger",
  "network": "devnet",
  "result": "pass",
  "summary": "93,353 of 93,353 accounts match the epoch 16 ledger.",
  "finished_at": "2026-12-23T08:41:07Z",
  "history": [{ "date": "2026-12-22", "result": "fail" }, { "date": "2026-12-23", "result": "pass" }]
}
```

`result` is `pass`, `fail` or `inconclusive` (a dependency was down, so nothing was
checked). `summary` is the check's one-line `RESULT:`. `history` holds the last
results, oldest first; the page shows the last 14. The page marks a result older
than 36 hours as stale. Write nothing in a result file that the public must not see:
no internal hosts, no run links to the private repository.

## Image and deploy

`.github/workflows/status-page.yml` builds the image on each pull request that
changes `status/`. After a merge to `main` it pushes
`ghcr.io/o1-labs/mina-indexer-status:<date>-<sha>` with `GITHUB_TOKEN`. The job
summary gives the digest.

The deploy is in `o1-labs/gitops-infrastructure`: an app on
`o1labs-hetzner-networks-2` with the `toolkit/workload` chart and an ingress for the
public hostname. To ship a change, set the image tag and digest there together, as for
the indexer.
