# [ladder] scale-out

Library only so far, nothing in the app yet. From `~/Code/rust/pao-live`:
- `cargo test -p pao --lib orders::scale_out` -> 16 passed.
- Failure case: `bad_ladders_are_refused` covers levels over 100%, a zero or negative price, and duplicate levels.
