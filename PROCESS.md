# Process

Two agent sessions share this repo: a **builder** and a **watchdog**. Temi owns the project; the orchestrator (Claude in chat) writes no code.

## Roles
- **Builder** works only in its own worktree (`../<repo>-builder` style checkout), on short-lived branches cut from `origin/main`. One PR per coherent change. It never merges, never reviews its own PR, never pushes to `main`.
- **Watchdog** works in the main checkout. It reviews every open PR against `PROGRESS.md`, the plan in `docs/`, and this file. It checks out the PR head, runs `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test`, and for every bug fix it reverts the fix locally to confirm the regression test fails without it. It posts its verdict as a PR comment starting `WATCHDOG: APPROVE` or `WATCHDOG: CHANGES`, with findings. On APPROVE it squash-merges with `gh pr merge --squash --delete-branch`. It never writes feature code; it may push a commit to a PR only for a trivial fix it names in its comment.

## Loop
1. Builder: branch, build, `cargo fmt && cargo clippy --all-targets -- -D warnings && cargo test`, update `PROGRESS.md`, push, `gh pr create` with what changed, how it was verified, and what is not verified.
2. Watchdog: polls `gh pr list` every few minutes, reviews oldest first, comments, merges or requests changes.
3. Builder: addresses `WATCHDOG: CHANGES` before starting new work, then rebases on `origin/main` and continues.

## Hard rules (both roles)
- Nothing is sent on chain. Simulation (`simulateTransaction`) only. No wallet is funded, imported or created with real value. No private key is committed; `keys/` and `*.keypair.json` stay ignored.
- No secrets in code, commits, PR text or logs (API keys come from env vars, e.g. `COINGECKO_API_KEY`, never written to files in the repo).
- Nothing is published outside this private repo (no public repos, posts or deploys) without Temi.
- Stop and write a `BLOCKED:` line in `PROGRESS.md` (and a PR comment if relevant) when something needs Temi.
