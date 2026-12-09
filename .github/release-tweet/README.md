# Release tweet thread

An **off-by-default** final step for the mainnet release watcher. When a manual dispatch of **Watch Mainnet Release** sets `tweet: true`, a confirmed Finney upgrade and finalized GitHub release start the `tweet-thread` job in the `release` environment.

## Flow and security

The workflow renders `template.md` with `build-thread.py`, obtains a GitHub OIDC token with audience `bittensor-release-tweet`, and sends the tweets and an idempotency key to `POST /thread` on the Worker. The Worker posts the reply chain to X. CI never holds X credentials.

The Worker accepts only a correctly signed GitHub OIDC token for `RaoFoundation/subtensor`, the `release` environment, and that audience. Live posting additionally requires the signed `job_workflow_ref` and `ref` to match `LIVE_WORKFLOW` (`watch-mainnet-release.yml`) and `LIVE_REF` (`refs/heads/main`). **The required reviewers on the `release` environment are the gate for every post.**

The idempotency key is `v<spec>`, one per release. A completed key returns HTTP 409 on a re-run; a partial thread resumes at the first unposted tweet. To deliberately repost, a maintainer must delete the `posted:v<spec>` KV key. A per-release Durable Object serializes requests and owns strongly consistent progress; KV is only its maintainer-visible mirror. KV has no compare-and-set, so the key plus the release environment's required reviewers are the guard against double runs. A lost post response or failed progress write requires reconciliation on X before retrying; the Worker will not automatically repeat an uncertain post.

X OAuth 2.0 refresh tokens rotate on every use. The Worker stores the current and previous tokens in Workers KV and writes the new token before posting. A weekly cron at Mondays 12:00 UTC refreshes an otherwise unused token. The X app is pay-per-use, so its account must have credits loaded.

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

The initial X refresh token must be stored under `refresh_token` in the configured KV namespace by the Worker operator.

## Enable and test

1. Create the `release` environment and configure required reviewers.
2. Set `RELEASE_TWEET_WORKER_URL` to `https://bittensor-release-tweet.inti-gate.workers.dev` as a repository or environment variable (not a secret).
3. Load X credits and deploy/configure the Worker.
4. Dispatch **Release Tweet Dry Run** with a version such as `v499`. It only renders the thread locally into the job summary; it never requests an OIDC token or calls the Worker.
5. To post, dispatch **Watch Mainnet Release** with `tweet: true`. The input defaults to `false`; scheduled runs never post.

Edit `template.md` to change the default wording. Its three sections always start separate tweets. The summary comes from the committed runtime release notes for the mainnet flow. Run the local checks with:

```sh
python3 -m unittest discover -s .github/release-tweet -p 'test_*.py'
cd .github/release-tweet/worker && node --test test/*.test.ts  # Node 22+
```
