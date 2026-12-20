#!/bin/sh
# Every check a commit has to pass before it reaches origin, in one place: the gate
# (.githooks/pre-push) runs them.
#   sh tools/checks.sh        from the repository's root
cargo fmt --check || exit 1
cargo clippy --all-targets --locked -- -D warnings || exit 1
cargo test --locked || exit 1
