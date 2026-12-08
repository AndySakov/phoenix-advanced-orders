# Watchdog 2 log (8 Dec 2026, EAT)

Started with [runtime], [orders], [guard], [fees]. Added [protect] and [liqguard] at 20:05. From 21:47, after watch-1 closed, every open PR. Watched until 23:15.

How each PR was checked: merge origin/main into the PR head locally, then `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and `cargo test` on that merge. Then a skim for safety, honesty and contract. Bug fixes were revert-confirmed: restore the old code and see the new test fail.

## Merged (merge time)
- runtime: #31 20:30, #35 20:35, #71 21:06, #79 21:31, #85 21:43, #94 21:56
- orders: #33 20:42 (carried #21, #26, #29, closed as landed through it), #72 21:09, #38 21:25
- guard: #25 20:51, #37 21:15, #81 21:39, #84 21:41, #91 21:48, #95 21:57
- fees: #22 20:44, #30 20:47, #49 21:23
- protect: #42 21:29, #52 21:43, #89 21:50, #93 21:55
- liqguard: #43 21:11, #64 21:37 (included #51), #90 21:46
- ladder: #78 21:52
- privy: #92 21:53, #102 22:31
- app-ui: #96 21:59, #97 22:07, #98 22:10, #99 22:15, #100 22:22, #101 22:28, #103 22:32
- Closed without merging: #68 (contained in #71).

Revert-to-confirm passed for #79, #81, #84, #85, #91 and #102 (#102 reproduces the live "Idempotency key was reused" 400). #89 was not revert-checked: its test calls a function the fix adds.

## Changes requested
- #30: `pao report` counted fills from reverted simulations. Fixed before merge.
- #101: the plain-words map turned "Phoenix's keeper would fill ... (not simulated)" into "Phoenix fills ...", stating fills that never happened. Fixed before merge.
- #37: merged with a must-fix (phantom loss from cached size against the original entry cost). #81 fixed it.

## Incidents
- 20:30 Merging #31 with `--delete-branch` closed #35, stacked on it. Branch restored, #35 reopened and retargeted to main. Lesson: retarget stacked PRs before deleting a base branch.
- 20:49 #62 was merged by watch-1 while it failed to build against main. Main was broken until #67 reverted it. #71 re-landed it. Rule from 21:00: check the merge with origin/main, not the PR head alone.
- My merge script once reported success on a failed merge and closed #51 early. Its content landed in #64. The script now exits non-zero on a failed merge.
- An automatic union of test-file conflicts interleaved two test functions in #89. Redone by hand. Test files now take only a diff3 append-only union.

## Open for Temi
- `POST /api/delegate` is unauthenticated (#92). Anyone using the public app can create a Privy wallet for any public owner/trader pair, capped at 200 per process. The cap resets on every pao-live restart. Nothing is signed or sent.
- Privy wallets have no owner, so the app secret alone can change their policy (#92).
- Each new wallet store creates one more identical Privy policy, and none are removed (#102).
- Stale-mark limit for the drawdown guard needs a number (#95).
- ~~Closes fail with `TraderCapabilityDenied` until Phoenix onboards our builder.~~ Resolved 2026-12-08: our builder was onboarded on 8 Dec (a deposit), and closes through it now pay the builder fee.
- Cloudflare holds pre-#97 UI files until its cache expires or the zone is purged once (#103).

## Follow-ups
- Runtime detail strings still say keeper, native, backstop and slot. The UI rewrites them in `plain()`. Changing them at the source would let that table shrink.
- Look up the Privy policy by content before creating one, so policies stop piling up.
- Not browser-tested by this watchdog: every check was cargo, `node --check` and code reading.
