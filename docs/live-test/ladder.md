# [ladder] scale-out

Library only so far, nothing in the app yet. From `~/Code/rust/pao-live`:
- `cargo test -p pao --lib orders::scale_out` -> 16 passed.
- Failure case: `bad_ladders_are_refused` covers levels over 100%, a zero or negative price, and duplicate levels.
- Shadow run against a real SOL long (simulated, nothing sent): `cargo run -q --bin shadow -- scale-out PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG SOL data/marks/sol-btc-600s.det 56.50:30 56.75:30 57.00:40 --stand-in-builder`
  -> three `fired` lines (56.5, 56.75, 57), closes of 90, 91 and 121 lots each `ok, 1 fill(s)`, three `taken` lines, last `position at the end 0 lots (started 302)`. Saved: `data/shadow/scale-out-long-PFaQCg-stand-in.txt`. The trader's position may have changed since; any SOL long from `scout traders SOL` works.
- Failure case: the same without `--stand-in-builder` (our builder isn't onboarded) -> every close `FAILED ... TraderCapabilityDenied`, retries ask for what is owed and never more (90, then 181, then 302), end `302 lots (started 302)`. Saved: `data/shadow/scale-out-long-PFaQCg-ours.txt`.
- Native take-profit legs (simulated placement, nothing sent): `cargo run -q --bin shadow -- scale-out-native PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG SOL 60:30 61:30 62:40 --stand-in-builder`
  -> three `leg` lines (90, 91, 121 lots), then three simulations, the last listing `#1: above 60 … max_size 90 lots`, `#2: above 61 … 91`, `#3: above 62 … 121`. Saved: `data/shadow/scale-out-native-long-PFaQCg-stand-in.txt`. Levels must be above today's SOL mark for a long; pick new ones if SOL has moved.
- Failure case: `… scale-out-native PFaQCgKcY7Zq46Svam4GPveopudgUUD8cTvTXjjpibG SOL 60:60 61:50` -> `Error: OverHundred`.
