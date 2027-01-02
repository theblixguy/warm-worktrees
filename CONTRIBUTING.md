# Contributing to Warm

Warm is open source. You can use, inspect, modify and fork the code under the [MIT licence](LICENSE.md).

Bug reports, feature requests, feedback and minimal reproductions are welcome through [GitHub Issues](https://github.com/theblixguy/warm-worktrees/issues).

Warm does not accept external pull requests, including changes to documentation. The maintainer implements all changes to retain control over the project's architecture, direction and long-term maintainability.

## Report a bug

When you [report a bug](https://github.com/theblixguy/warm-worktrees/issues/new?template=bug_report.yml), describe what happened and what you expected. Include the commands you ran and any edits or worktree switches between builds.

If Warm rebuilt more than you expected, run `warm explain` after the build and include the relevant output. Remove any private information before you post it.

## Request a feature

When you [request a feature](https://github.com/theblixguy/warm-worktrees/issues/new?template=feature_request.yml), describe what you want to do and what gets in the way. An example command or the output you'd like to see can help.

## Development

You'll need Rust 1.101.0 or later to build Warm and the Xcode Command Line Tools if you're on macOS. The default rustup installation includes rustfmt and Clippy.

You can build the release executable at `target/release/warm` with `cargo build --locked --release --bin warm`. If you want to install it from your checkout, run `cargo install --locked --path .`.

### Run the checks

The integration tests use Swift 6 or later, Cargo, npm, Clang and Expect. The worktree tests require Git 2.98 or later with nanosecond support and enable nanosecond comparisons in their own repositories.

For the TypeScript tests, put `tsc` from TypeScript 7.0.2 on your `PATH` or set `WARM_TEST_TSC` to its absolute path.

On Linux, install `getfacl` and `setfacl` and point `TMPDIR` at a writable directory on a filesystem that supports reflinks and POSIX access control lists (ACLs).

You can run the same checks as CI from the repository root.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
```

Use `cargo fmt --all` to format your changes. If you want to check the types before you run the tests, use `cargo check --all-targets`.
