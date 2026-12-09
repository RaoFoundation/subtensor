# Release tweet thread

An **off-by-default** final step for the mainnet release watcher. When a manual dispatch of **Watch Mainnet Release** sets `tweet: true`, a confirmed Finney upgrade and finalized GitHub release start the `tweet-thread` job in the `release` environment.

## Flow and security

The workflow renders `template.md` with `build-thread.py`, obtains a GitHub OIDC token with audience `bittensor-release-tweet`, and sends the tweets and an idempotency key to `POST /thread` on the Worker. The Worker posts the reply chain to X. CI never holds X credentials.

The Worker accepts only a correctly signed GitHub OIDC token for `RaoFoundation/subtensor`, the `release` environment, and that audience. **The required reviewers on the `release` environment are the gate for every post.** The idempotency key is `<tag>-<workflow run id>`; a repeat with the same key returns HTTP 409 instead of posting a second thread.

X OAuth 2.0 refresh tokens rotate on every use. The Worker stores the current and previous tokens in Workers KV and writes the new token before posting. A weekly cron at Mondays 12:00 UTC refreshes an otherwise unused token. The X app is pay-per-use, so its account must have credits loaded.

## Worker

- Name: `bittensor-release-tweet`
- URL: `https://bittensor-release-tweet.inti-gate.workers.dev`
- Cloudflare account: Inti Tech
- KV namespace: `bittensor-release-tweet-tokens`
- Secrets: `X_CLIENT_ID`, `X_CLIENT_SECRET`, `ADMIN_TOKEN`
- Variables: `GITHUB_REPOSITORY`, `GITHUB_ENVIRONMENT`, `OIDC_AUDIENCE`, `X_USERNAME`

Deploy from `worker/` (do not deploy merely to test this repository change):

```sh
CLOUDFLARE_ACCOUNT_ID=... npx wrangler deploy
npx wrangler secret put X_CLIENT_ID
npx wrangler secret put X_CLIENT_SECRET
npx wrangler secret put ADMIN_TOKEN
```

The initial X refresh token must be stored under `refresh_token` in the configured KV namespace by the Worker operator.

## Enable and test

1. Create the `release` environment and configure required reviewers.
2. Set `RELEASE_TWEET_WORKER_URL` to `https://bittensor-release-tweet.inti-gate.workers.dev` as a repository or environment variable (not a secret).
3. Load X credits and deploy/configure the Worker.
4. Dispatch **Release Tweet Dry Run** with a version such as `v499`. The default prints the thread in the job summary without an OIDC token or Worker request. `send_dry_run: true` additionally validates authentication and tweet lengths with the Worker, but never posts.
5. To post, dispatch **Watch Mainnet Release** with `tweet: true`. The input defaults to `false`; scheduled runs never post.

Edit `template.md` to change the default wording. Its three sections always start separate tweets. The summary comes from the committed runtime release notes for the mainnet flow. Run the local checks with:

```sh
python3 -m unittest discover -s .github/release-tweet -p 'test_*.py'
cd .github/release-tweet/worker && node --test test/*.test.ts  # Node 22+
```
