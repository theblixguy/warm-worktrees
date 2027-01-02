<p align="center">
  <img src="docs/assets/worktrees-cargo.png" alt="Cargo compiles both greeting and hello in the direct build. When Warm reuses the build checkout from main, Cargo recompiles only hello." width="100%" />
</p>

<h1 align="center">Warm</h1>

<p align="center">Warm helps you avoid rebuilding the same dependencies in every Git worktree.</p>

<p align="center">
  <a href="https://github.com/theblixguy/warm-worktrees/actions/workflows/test.yml?query=branch%3Amain"><img src="https://github.com/theblixguy/warm-worktrees/actions/workflows/test.yml/badge.svg?branch=main" alt="Test workflow status on main" /></a>
  <a href="https://crates.io/crates/warm-worktrees"><img src="https://img.shields.io/crates/v/warm-worktrees" alt="Warm version on crates.io" /></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/Rust-1.101.0%2B-orange?logo=rust" alt="Minimum Rust version 1.101.0" /></a>
  <a href="LICENSE.md"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT License" /></a>
</p>

- [Prerequisites](#prerequisites)
- [Installation](#installation)
- [Run your first build](#run-your-first-build)
- [How Warm works](#how-warm-works)
- [User guide](#user-guide)
- [Development](#development)
- [Licence](#licence)

## Prerequisites

You'll need Git, your project's usual build tools and a filesystem that supports copy-on-write clones.

- On **macOS**, the default filesystem (APFS) supports file cloning.
- On **Linux** (experimental), use a filesystem that supports reflinks, such as Btrfs or XFS with reflinks enabled.

## Installation

On macOS or Linux with glibc, you can install a prebuilt binary with Homebrew.

```sh
brew install theblixguy/tap/warm
```

You can also install the binary with [Cargo Binstall](https://github.com/cargo-bins/cargo-binstall).

```sh
cargo binstall warm-worktrees
```

To build from source, install the crate from [crates.io](https://crates.io/crates/warm-worktrees) with Rust 1.101.0 or later.

```sh
cargo install --locked warm-worktrees
```

You can also download an archive from [GitHub Releases](https://github.com/theblixguy/warm-worktrees/releases), extract it and put `warm` on your `PATH`.

## Run your first build

You can use `warm run` in any Git worktree, including one you create with `warm worktree add`.

### Reuse builds across worktrees

Create your worktrees in Git or your editor as usual, then put `warm run --` before your build or test command. For example, when you run the tests in a Rust project, Cargo can reuse dependencies it built with Warm on another branch.

```sh
warm run -- cargo test
```

Warm recognises build directories for Cargo, SwiftPM and Xcode scheme builds without a configuration file. It can also find the build info for a single incremental TypeScript project when you run `tsc` directly. For a custom build, you can [tell Warm which paths to keep](docs/configuration.md#project-settings).

### Create a worktree and build there

You can use `warm worktree add` in place of `git worktree add` so unchanged tracked files share disk space across worktrees. Once you've [enabled nanosecond comparisons in Git 2.98 or later](GUIDE.md#choose-a-path-for-a-new-worktree), you can create a branch and run your usual commands in the new worktree.

```sh
warm worktree add -b feature/search ../search
cd ../search
cargo test
```

Here Cargo builds in the new worktree's own `target/` directory. You can also use [`warm run -- cargo test`](GUIDE.md#use-both-commands-together) from the same worktree to run the tests in a separate checkout that Warm can reuse across branches.

## How Warm works

Say you're halfway through a feature when someone asks you to test a pull request. You can leave your edits in place and check out the pull request in a second worktree.

If you built the feature with `warm run`, your build tool's output is in a Git worktree that Warm manages, called a _build checkout_. That first build can take as long as a clean build, but when you run `warm run` from the pull request's worktree, Warm can use the same build checkout and your build tool can reuse its previous output. To see which checkout Warm used and how many files it reused, run `warm explain`.

We built each project in one worktree, then switched to another with a different edit. The chart shows how long the build took after the switch and how much disk space we used over the full sequence. See the [measurements for each run](bench/results/worktree-switch.json) and the [benchmarks for edits and concurrent builds](BENCHMARKS.md).

![After the worktree switch, builds with Warm took 63.8% to 77.9% less time and used 45.4% to 50.5% less disk space across Firefox for iOS, SwiftSyntax, ripgrep and VS Code.](docs/assets/worktree-switch-benchmarks.png)

All worktrees in a repository share the same pool of build checkouts. If you want to test two fixes at once or have agents on separate branches, you can [run the builds in parallel](docs/configuration.md#set-build-and-disk-limits) in separate checkouts. Warm uses copy-on-write clones for your saved files and [reusable caches](docs/build-tools.md), so the copies share disk space until they change.

If you usually rebuild in one worktree, your build tool has its previous output and you're better off building there directly. Building directly also works well across worktrees if your build tool can fetch most of the outputs it needs from a shared cache. For example, if you use [Bazel's remote cache](https://bazel.build/remote/caching), Bazel can reuse those outputs when you build on a new branch.

## User guide

The [user guide](GUIDE.md) covers other ways to use Warm.

- [Build directly in your editor with a cache from another worktree](GUIDE.md#keep-a-worktree-open-in-your-editor)
- [Run a watcher or Git hook in your own worktree](GUIDE.md#run-in-your-own-worktree)
- [Copy build products back to your worktree](GUIDE.md#return-files-from-a-build)
- [Install dependencies or generate files before a build](GUIDE.md#prepare-a-build-checkout)

You can find all the settings for `warm.json5` in the [configuration reference](docs/configuration.md). If a build takes longer than you expected, the [troubleshooting guide](docs/troubleshooting.md) explains what to look for in `warm explain`.

For help with a command, run `warm --help` or `warm run --help`. If you need the command names and options in a script, use `warm commands --json`.

## Development

We welcome bug reports and feature requests. See the [contributing guide](CONTRIBUTING.md) for details. Warm does not accept external pull requests.

Run `cargo run --bin warm -- <arguments>` to try a change from your checkout. The [development guide](CONTRIBUTING.md#development) covers the tests, formatter, linter and release build.

## Licence

Warm is available under the [MIT licence](LICENSE.md).
