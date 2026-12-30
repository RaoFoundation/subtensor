---
name: ai-review
description: Work with the AI review on your own pull request to RaoFoundation/subtensor. Use when the check `ai-review` is red or its threads are open, or to wait for or start a review.
---

# AI review of your pull request

Every push starts a review. It opens a thread for each `CRITICAL`, `HIGH` and `MEDIUM`
finding; all threads must be closed before the merge. Replace `<N>`, `<number>`, `<id>`.

- **Open threads:**
  `gh api graphql -F n=<N> -f query='query($n:Int!){repository(owner:"RaoFoundation",name:"subtensor"){pullRequest(number:$n){reviewThreads(last:100){nodes{id isResolved path line comments(first:50){nodes{fullDatabaseId author{login} body}}}}}}}' --jq '.data.repository.pullRequest.reviewThreads.nodes[]|select(.isResolved|not)|{id,path,line,number:.comments.nodes[0].fullDatabaseId,comments:[.comments.nodes[]|{author:.author.login,body}]}'`
- **The finding is right:** fix the cause and push. The review answers and closes the thread.
- **The finding is wrong:** reply with the reason and `path:line` as evidence:
  `gh api repos/RaoFoundation/subtensor/pulls/<N>/comments/<number>/replies -f body='<reason>'`
  Then close it if you have write access:
  `gh api graphql -f id=<id> -f query='mutation($id:ID!){resolveReviewThread(input:{threadId:$id}){thread{isResolved}}}'`
  Otherwise the review judges your reply with the next push. Nothing left to push? Start a full review.
- **The review rejected your reply:** it says why in the thread. Do not argue again and do not close the thread. Fix it if that is cheap and right; otherwise leave the decision to your user, who can close it.
- **The finding is right, but you want to accept it:** that is your user's decision. Never close a thread without a reason.
- **Wait for the review of a push:** `gh run watch --exit-status --repo RaoFoundation/subtensor "$(gh run list --repo RaoFoundation/subtensor --workflow ai-review.yml --commit "$(git rev-parse HEAD)" --limit 1 --json databaseId --jq '.[0].databaseId')"`
- **Full review:** `gh workflow run ai-review.yml --repo RaoFoundation/subtensor -f pr_number=<N>`. After a few seconds, wait for it with the command above, but with `--event workflow_dispatch --user "$(gh api user --jq .login)"` instead of `--commit ...`.
- **Update the check** after closing a thread or after a full review, without the model: `gh run rerun <run of the last push> --failed --repo RaoFoundation/subtensor`

`LOW` findings and likely nits are in the summary comment and never block.
