# Release tweet thread

An **off-by-default** final step for the mainnet release watcher. When a manual dispatch of **Watch Mainnet Release** sets `tweet: true`, a confirmed Finney upgrade and finalized GitHub release start the approval-free `tweet-preview` job. It writes the thread and a self-contained X-styled `preview.html` to the job summary and run artifacts. Only after that artifact exists does `tweet-thread` request `release` environment approval. A manual dispatch can also retry a release that an earlier scheduled watcher already finalized. The watcher requires the finalized release target, immutable tag, and protected mainnet mirror to identify the same commit as the confirmed runtime, then revalidates the on-chain code hash after environment approval.

## Flow and security

The preview workflow renders `template.md` with `build-thread.py` and `render-preview.py`, then uploads `tweets.json` and `preview.html` in one `release-tweet-preview-v<spec>` artifact. The preview job has no environment or OIDC permission. On the workflow run page, open the **Preview release thread before approval** job summary for the thread text and links to the run page and artifact; download the artifact and open `preview.html` for the X-styled cards, reply chain, and weighted character counts. This uses ordinary workflow artifacts, not the separate PR-docs Vercel preview system. **The reviewer must inspect the preview before approving the `release` environment.** After approval, the posting job downloads and verifies the preview artifact, revalidates the finalized runtime, obtains a GitHub OIDC token with audience `bittensor-release-tweet`, and sends that exact `tweets.json` and an idempotency key to `POST /thread`. The Worker posts the reply chain to X. Before requesting the token, the workflow requires `RELEASE_TWEET_WORKER_URL` to exactly match the documented Worker HTTPS URL, so a misconfigured variable cannot redirect the bearer token. CI never holds X credentials.

The Worker accepts only a correctly signed GitHub OIDC token for `RaoFoundation/subtensor`, the `release` environment, and that audience. Live posting additionally requires the signed `job_workflow_ref` and `ref` to match `LIVE_WORKFLOW` (`watch-mainnet-release.yml`) and `LIVE_REF` (`refs/heads/main`). **The required reviewers on the `release` environment are the gate for every post.**

The idempotency key is `v<spec>`, one per release. Progress is recorded in Workers KV under `posted:v<spec>` as each tweet is accepted: a completed key returns HTTP 409 on a re-run, and a partial thread resumes at the first unposted tweet. KV is eventually consistent and has no compare-and-set, so the Worker cannot exclude two simultaneous requests for one key. Two things stand in for that: the `tweet-thread` job runs in a per-release workflow `concurrency` group, and the `release` environment's required reviewers gate every post. **If a live run fails or is cancelled partway, check the @bittensor timeline for what actually posted before re-dispatching**, because a tweet X accepted just before a failure may not be recorded yet. This is a known limitation of the deployed Worker; see Hardening below.

X OAuth 2.0 refresh tokens rotate on every use and remain in Workers KV under `refresh_token` and `refresh_token_prev`, exactly as in the deployed Worker. The existing KV refresh lock serializes live posts, admin checks, and the weekly cron; rotated tokens are persisted in KV before posting. The cron runs Mondays at 12:00 UTC. The X app is pay-per-use, so its account must have credits loaded.

## Worker

- Name: `bittensor-release-tweet`
- URL: `https://bittensor-release-tweet.inti-gate.workers.dev`
- Cloudflare account: Inti Tech
- KV namespace: `bittensor-release-tweet-tokens`
- Secrets: `X_CLIENT_ID`, `X_CLIENT_SECRET`, `ADMIN_TOKEN`
- Variables: `GITHUB_REPOSITORY`, `GITHUB_ENVIRONMENT`, `OIDC_AUDIENCE`, `LIVE_WORKFLOW`, `LIVE_REF`, `X_USERNAME`

Deploy from `worker/` (do not deploy merely to test this repository change):

```sh
npm ci
CLOUDFLARE_ACCOUNT_ID=... npx wrangler deploy
npx wrangler secret put X_CLIENT_ID
npx wrangler secret put X_CLIENT_SECRET
npx wrangler secret put ADMIN_TOKEN
```

The initial X refresh token must be stored under `refresh_token` in the configured KV namespace by the Worker operator. If the session must be replaced, revoke the old X session, put the new token in `refresh_token`, remove the obsolete `refresh_token_prev`, then run the read-only admin check before allowing a live post:

```sh
curl --fail-with-body -X POST \
  -H "Authorization: Bearer $ADMIN_TOKEN" \
  'https://bittensor-release-tweet.inti-gate.workers.dev/admin/check'
```

`/admin/check` refreshes through the existing KV rotation and performs only the read-only `/users/me` request.

To deliberately repost or reset a release after manually reconciling its visible X thread, delete its `posted:v<spec>` key from the KV namespace. This permits duplicate public posts, so use it only after the old thread has been accounted for.

## Hardening

The Worker source here is exactly the source deployed as `bittensor-release-tweet`. An earlier revision of this change added a per-release Durable Object (serialized posting, in-flight markers, reconciliation holds), an admin `DELETE /thread`, manual redirect handling on the X requests, and a JWKS refresh cooldown. It does not yet verify that the stored X token belongs to the configured account before posting; until it does, run `/admin/check` after seeding a token and confirm it reports the expected username. Those need a Worker deploy and a Durable Object migration, so they are not included. They remain in this PR's history (commit `6114caf10`) for a follow-up Worker change that is deployed together with its source.

## Enable and test

1. Create the `release` environment and configure required reviewers.
2. Set `RELEASE_TWEET_WORKER_URL` to `https://bittensor-release-tweet.inti-gate.workers.dev` as a repository or environment variable (not a secret).
3. Load X credits and deploy/configure the Worker.
4. Dispatch **Release Tweet Dry Run** with a version such as `v499`. It uses the same renderer as live posting: the final release's immutable tag target and committed runtime summary, the spec suffix, and the default upgrade-notes URL. The optional notes-URL input overrides only that final URL. It writes the thread to the job summary and uploads the same HTML preview in `release-tweet-preview-v<spec>`. It never requests an OIDC token or calls the Worker.
5. To post, dispatch **Watch Mainnet Release** with `tweet: true` and `announce_dry_run: false`. Review the job summary and downloaded HTML artifact, then approve `release` only when that exact thread should go live. The tweet input defaults to `false`; scheduled runs and announcement-preview dispatches never post.

Edit `template.md` to change the default wording. Its three sections always start separate tweets. The summary comes from the committed runtime release notes for the mainnet flow. Run the local checks with:

```sh
python3 -m unittest discover -s .github/release-tweet -p 'test_*.py'
cd .github/release-tweet/worker && node --test test/*.test.ts  # Node 22+
```
