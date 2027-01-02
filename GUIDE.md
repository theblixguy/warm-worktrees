# Warm user guide

You can use Warm from any Git worktree without a configuration file.

Use [`warm run`](#build-across-related-worktrees) to reuse builds across worktrees. You can also [create a worktree with `warm worktree add`](#choose-a-path-for-a-new-worktree) and build there as usual, or [use both commands together](#use-both-commands-together).

## Build across related worktrees

Put `warm run --` before your usual build or test command. For example, in a Rust project you can run the tests on `main` and check what Warm reused.

```sh
warm run -- cargo test
warm explain
```

Warm [clones your saved files](docs/troubleshooting.md#file-cloning-fails) into a separate Git worktree called a _build checkout_ and runs `cargo test` there.

Your first build with Warm can take as long as a clean build because Cargo now has a separate `target/` directory in the build checkout. If you switch to another worktree in the same repository and repeat the command, Warm can use the same checkout and Cargo can reuse the dependencies it built there.

The output of `warm explain` shows which checkout Warm used and which paths it kept. The [build tool guide](docs/build-tools.md) explains what Cargo, SwiftPM, Xcode and TypeScript can reuse.

## Choose a path for a new worktree

You can use `warm worktree add` in place of `git worktree add` so the two worktrees share disk space for unchanged tracked files. Warm clones files that match the requested revision and leaves Git to check out files that differ, need a line ending conversion or come from another filesystem.

For `warm worktree add`, use Git 2.98 or later with nanosecond support in your terminal, editor and any other tool that accesses the worktree. Without that precision, Git can miss an edit that preserves a file's size and modification time.

Keep the default settings for `core.trustctime` (`true`) and `core.checkStat` (`default`). To enable nanosecond comparisons, run this command once in your repository.

```sh
git config core.useNanosec true
```

Choose a path outside your worktree on the same volume. The parent directory must exist and the filesystem must support copy-on-write clones. For example, you can create `../search` on a new branch called `feature/search` and run the tests there.

```sh
warm worktree add -b feature/search ../search
cd ../search
cargo test
```

Cargo starts with a fresh `target/` directory in the new worktree. Warm copies a [cache from your original worktree](#keep-a-worktree-open-in-your-editor) only if you ask it to.

For an existing branch, use `warm worktree add ../search feature/search`. If [worktree creation fails](docs/troubleshooting.md#worktree-creation-fails), check `warm worktree list` before you try again.

## Use both commands together

You can build and debug your app in your editor and use `warm run` for the test suite. In the new worktree, repeat the commands you ran on `main`.

```sh
warm run -- cargo test
warm explain
```

If Warm reuses the build checkout from `main`, you'll see `target/` under `Kept during sync` in `warm explain`. Cargo can reuse the dependencies it built there while your editor continues to use the new worktree's own `target/` directory.

When you're finished, run `warm worktree remove ../search` from the original worktree.

## Run builds in parallel

All worktrees in a repository share a pool of build checkouts. If you start two builds at once with `warm run`, Warm uses a separate checkout for each build. The [default limit](docs/configuration.md#set-build-and-disk-limits) is three builds at a time across all your repositories. You can check the queue with `warm status`.

## Return files from a build

Build products stay in the build checkout by default. If you need the package that `make build` writes to `dist`, use `--output` to copy it back to your worktree after a successful build.

```sh
warm run --output dist -- make build
```

Specify paths relative to the worktree root and repeat `--output` for each product you need. Warm refuses to overwrite tracked files or anything you edited at the destination during the build. If you switch commits as Warm copies the products back, it stops and rolls back any replacements it can safely undo.

On macOS, `warm run --symbols out/tool -- ./build-debug.sh` uses the Xcode Command Line Tools to return the binary with its dSYM.

If your command edits source files, you can bring those edits back with `--write-back`. For example, `warm run --write-back -- ./update-snapshots` can add, edit or delete snapshot files without changing your Git index. If you edit the same file during the build, Warm keeps your edit and reports the conflict. See [how to recover from an interruption](docs/troubleshooting.md#a-build-was-interrupted) if you stop the command partway through.

## Run in your own worktree

You can run a watcher in your own worktree with `--in-place` so it sees your edits as you save them and leaves the build checkout free.

```sh
warm run --in-place -- npm run watch
```

A build checkout has a detached HEAD and a separate Git index, so use `--in-place` for a [Git hook](docs/troubleshooting.md#a-hook-uses-the-wrong-git-index) or a script that needs your branch name, staged changes or terminal. To run the command in another worktree or subdirectory, add `--from <directory>`.

Warm applies your project's `env` settings and the command writes to its usual output paths. Preparation steps, build profiles and build history apply only to builds in the pool.

## Use Warm in a project script

If your team uses `make test`, you can keep that command and put `warm run -- cargo test` in the Makefile recipe. You can wrap `xcodebuild` the same way in a shell script.

In an npm project, you can keep `npm run build` and change the `build` script in `package.json`. This example runs TypeScript in a build checkout and copies the compiled files back to `dist` in your worktree.

```json
{
  "scripts": {
    "build": "warm run --output dist -- tsc -p ."
  }
}
```

## Prepare a build checkout

If TypeScript is a local dependency, the build checkout needs its own copy of `node_modules`. You can ask Warm to install the packages in your lockfile before it runs `tsc` by adding a `prepare` step to `warm.json5` at the worktree root.

```json5
{
  prepare: [
    {
      run: ["npm", "ci"],
      inputs: ["package.json", "package-lock.json"],
      outputs: ["node_modules"],
    },
  ],
}
```

On the first build in each checkout, Warm runs `npm ci` at the checkout root and checks that it produced `node_modules`. Later builds can reuse that installation until a listed input changes, you edit the step or `node_modules` goes missing.

If the installation depends on a project `.npmrc`, add it to `inputs` too. The [configuration reference](docs/configuration.md#preparation-steps) explains how to include ignored files, watch environment variables and run a step for specific commands.

## Keep a worktree open in your editor

You can choose where to put a new worktree with [`warm worktree add`](#choose-a-path-for-a-new-worktree) or let Warm [reuse a worktree](#reuse-a-managed-editing-worktree) with `warm acquire`.

The [built-in profiles](docs/build-tools.md) apply to builds in the pool. If you build directly in your editor and want a cache from your original worktree, commit the [`copyToNewCheckouts` setting](docs/configuration.md#start-a-new-checkout-with-an-existing-cache) before you create the branch so both worktrees list the cache.

### Reuse a managed editing worktree

You can use `warm acquire` to check out a branch in a worktree that Warm manages. The command prints the path, so you can create a branch at the current commit and switch to its worktree in one step.

```sh
cd "$(warm acquire -b feature/search)"
```

For an existing branch, use `warm acquire feature/search`. If you build directly in your editor, tell Warm which caches to keep when you switch branches. For Cargo, you can set `retain: ["target"]` in `warm.json5`.

Once you've committed your changes, close the editor and stop any watchers. Run `warm release` in the managed worktree or `warm release feature/search` from another worktree. Warm checks for local changes and unfinished Git operations before it makes the worktree available for another branch.

### Run other Git commands

Warm passes `warm clone` and all `warm worktree` subcommands except `add` directly to Git. You can also use `warm git` for any Git command, including `git worktree add` with options that Warm doesn't support.

For example, `warm git status` shows changes in your worktree, while `warm status` shows Warm's builds and checkouts.

## Inspect builds and reclaim space

If a build takes longer than you expected, run `warm explain` to see why Warm skipped a cache or repeated a preparation step. You can also [find the build log](docs/troubleshooting.md#a-build-did-more-work-than-expected) with `warm history`.

To see how much space each build checkout takes up, run `warm pool list` with `--sizes`. You can then preview which checkouts Warm would remove if you kept the most recently used one.

```sh
warm pool list --sizes
warm pool prune --keep 1 --dry-run
```

On APFS, files in different checkouts can [share disk blocks](https://developer.apple.com/documentation/foundation/about-apple-file-system#Clones-Reduce-the-Cost-of-Copying), so deleting a checkout may free less space than its listed size. Omit `--dry-run` to remove the checkouts in the preview.

For a preview that includes released editing worktrees and cache snapshots, run `warm prune --dry-run`. Both prune commands keep the shared compiler cache. If you'd like Warm to remove idle build checkouts when space runs low, set a [free-space target](docs/configuration.md#set-build-and-disk-limits).
