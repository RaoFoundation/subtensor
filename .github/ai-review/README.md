# AI review

One reviewer reads every pull request, driven by
[`ai-review.yml`](../workflows/ai-review.yml). It looks for mistakes and security
problems, writes one summary comment and opens threads for what has to be fixed.

| File | Purpose |
| --- | --- |
| `review.md` | The reviewer's instructions: how to look, what a finding is, severities, output |
| `codex-output-schema.json` | The JSON the reviewer must return |
| `prefetch.sh` | Fetches all GitHub context into `/tmp/ai-review-context/`, so Codex needs neither tokens nor network |
| `threads.py` | Reads the review threads from GitHub: what is open, fixed or decided |
| `scope.py` | Decides whether a round reviews everything, only the changes, or nothing |
| `post_review.py` | Posts the summary comment and the review threads |

## What blocks a merge

`main` requires every review thread to be resolved. Findings that are `CRITICAL`, `HIGH`
or `MEDIUM` open a thread. The check is red while one of the review's own `CRITICAL` or
`HIGH` threads is open. `LOW` findings are one line each in the summary comment, and
likely nits are in a collapsed block there; neither has a thread or an effect on the
check. A `CRITICAL` finding never counts as a nit.

The threads are the review's only memory:

- **Fixed:** the next round answers "Fixed in `<commit>`" and closes the thread. It does the
  same with "Withdrawn" if an answer in the thread shows that the finding was wrong. If the
  finding stays, it replies why, once per answer. If the
  problem comes back, it gets a new thread. If somebody reopens the thread, it counts again.
- **Closed by somebody with write access:** that is a decision, with or without a reason.
  The problem is not reported again, unless it is `CRITICAL` or `HIGH`
  now and the thread is less serious. The new thread then replaces the old one.
  An answer alone does not close a finding. Reopening the thread takes the decision back.
- **Closed by anybody else:** it does not count, and the next round opens a new thread.
- **Severity:** the one in the thread counts, whatever a later round calls the problem.
- **No line in the diff:** the thread is on the changed file that the finding names, or
  else on the first changed file.
- **Thread could not be opened or closed:** the summary says so, and the next round reviews
  everything again. If it could not be opened, the check is red; if it could not be closed,
  the thread still counts.

The check only changes when the review runs. After closing the last thread, rerun only the
job `ai-review`, or push. It needs no model: if this commit has a
published review, only the threads count. If not, the job says that all jobs have to run. Threads of the two reviewers before this one do not turn the check red.

Pull requests that the release app opens with the source of a live runtime get the
same review, but only in the summary comment: that source cannot change any more.

## What a round reviews

| Round | Review |
| --- | --- |
| Draft | None until it is marked ready, or on demand (below) |
| First review, manual run, author without write access, new target branch, files left unread in the last round | Everything |
| Any other push | What changed since the last review, and the open threads |
| The pull request itself changed nothing (merge of `main`, clean rebase, squash, new commit message) | Nothing, the check follows the threads |

Because the check is not required, a pull request that was just marked as ready can be
merged before its first review has finished.

`scope.py` compares contents, not history: it replays the reviewed change onto the new
base and looks at what differs. The last line of the summary comment holds the last
published run, the reviewed commit and the target branch; without it, the next round
reviews everything. A round that
failed or was cancelled leaves it as it was, so the next round covers everything since
then. Changing the target branch does not start a review; push or start one by hand.

Several pushes in a row do not start several reviews: the running one finishes, and then
one more covers everything up to the newest commit. A push also replaces a manual run
that is still waiting; start it again if it was cancelled.

A round that sees only the changes cannot find what an earlier round missed. For a
full review at any time, for example before merging a large pull request, start one by
hand. It may report everything again, at any severity:

```bash
gh workflow run ai-review.yml --repo RaoFoundation/subtensor -f pr_number=<N>
```

## Model

The action installs the newest Codex, which brings its current default model, so the
review follows new models by itself. `ai-review.yml` only sets the reasoning effort, to
medium. To pin a model or a Codex version, for example if a new default does worse, add
`model` or `codex-version` to the Codex step.
A round without a usable review turns the check red and says so in the summary comment;
run it again.

## Required repo secrets

| Secret | Used by | Required |
| --- | --- | --- |
| `OPENAI_API_KEY` | Codex | **Yes** |

## Security model

| Trust boundary | Mechanism |
| --- | --- |
| The PR changes the reviewer's instructions | Prompt, schema, scripts and `AGENTS.md` are read from the base branch into `/tmp/ai-review-trusted/`, or all from `main` if the base branch is older than this review. A missing file stops the job. Every change to them is a `HIGH` finding that a maintainer has to accept. The workflow file itself comes from the pull request for branches of this repository, as in every workflow here: whoever can push there is trusted |
| `AGENTS.md` or skills in the PR act as instructions | Codex starts outside the checkout, so it does not load them. It gets the `AGENTS.md` of the base branch |
| Text in the PR makes Codex call `gh` | Codex runs with no `GH_TOKEN` and no `OPENAI_API_KEY` in env, in a job whose token can only read |
| PR code runs with a write token | The job with the model can only read. A second job publishes: it takes the scripts from the base branch and the result as data, and has no checkout of the PR. It has `contents: write` because GitHub asks for that to close a thread |
| A finding gets lost | Everything that blocks is a thread on GitHub, and the check is worked out from the threads as they are at the end of the job. A summary that was edited or deleted changes nothing. A new `HIGH` that the model calls a likely nit does not block |
| An old verdict is taken for a new commit | The summary names the commit it is for, and a failed or timed-out round says which commit has no review |
| A forged marker makes a later push skip the review | `scope.py` only trusts the summary comment of the reviewer's own account, `post_review.py` removes markers from the model's text, and every doubt ends in a full review |
| `OPENAI_API_KEY` leakage from Codex | Held only in the proxy's process memory (codex-action handles this), shielded by `drop-sudo` |

## Updating pinned action versions

Every third-party action used in the AI-review workflows is pinned to an
immutable commit SHA (with the major-version tag in a trailing comment), e.g.
`openai/codex-action@e0fdf01220eb9a88167c4898839d273e3f2609d1 # v1.8`. Mutable
tags like `@v1` would let an upstream maintainer (or compromised account)
silently swap in attacker-controlled code that runs with our OpenAI key.

To update a pinned action:

```bash
# Look up the current SHA for the desired ref
gh api repos/<owner>/<repo>/git/refs/tags/<ref> --jq '.object.sha'
```

Open a PR that updates the SHA and the trailing version comment.

## Fork PR handling

The repository secret `OPENAI_API_KEY` is not
exposed to `pull_request` events from forks, and the default token is read-
only, so the Codex steps cannot run on a fork auto-trigger.

The job still runs on fork PRs and fails in the "Fork PR advisory" step with a clear
message that a maintainer has to start it. This is intentional: a skipped required check
is treated by GitHub Branch Protection as satisfied, which would silently
bypass the security gate for exactly the contributor class that needs it most
(fork PRs from untrusted authors). Failing the check instead keeps the gate
red until a maintainer explicitly clears it.

**To AI-review a fork PR:** a nucleus member dispatches the workflow with
the PR number. `workflow_dispatch` runs in base context with secrets
available and performs the real review.

```bash
gh workflow run ai-review.yml --repo RaoFoundation/subtensor -f pr_number=<N>
```

## As a required check

The check is called `ai-review`. It is not in the ruleset of `main` today; the review
threads are what blocks a merge. GitHub counts a skipped check, such as on a draft, as
passed.
