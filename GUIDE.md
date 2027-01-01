# Warm user guide

- [Build across related worktrees](#build-across-related-worktrees)
- [Return files from a build](#return-files-from-a-build)
- [Run in your own worktree](#run-in-your-own-worktree)
- [Use Warm in a project script](#use-warm-in-a-project-script)
- [Prepare a build checkout](#prepare-a-build-checkout)
- [Apply settings to a particular command](#apply-settings-to-a-particular-command)
- [Start a new checkout with an existing cache](#start-a-new-checkout-with-an-existing-cache)
- [Share a compiler cache across worktrees](#share-a-compiler-cache-across-worktrees)
- [Set build and disk limits](#set-build-and-disk-limits)
- [Keep a worktree open in your editor](#keep-a-worktree-open-in-your-editor)
- [Review changes to build and test commands](#review-changes-to-build-and-test-commands)
- [Inspect builds and reclaim space](#inspect-builds-and-reclaim-space)
- [Configuration reference](#configuration-reference)
- [Development](#development)

## Build across related worktrees

Run `warm run -- <command>` from whichever worktree you want to build. Warm takes the saved files from that worktree and runs the command in an available build checkout. All worktrees in the repository share the same pool. If you create a branch based on your feature branch, you can reuse the same build checkout even if `main` is several commits behind.

Pooled builds require a filesystem that can clone files between your worktree and the build checkout, such as APFS on macOS or reflink-enabled XFS on Linux. Warm checks that it can clone a file before starting the command, even when the worktree has no files to copy. If a clone fails while Warm is saving or restoring a cache, it reports the error. You can still use `warm run --in-place` and inspect your checkouts on a filesystem without cloning support.

With Swift 6.2.4, 6.4.2 and 6.4.3 on Linux, SwiftPM can reuse an old object file when the source changes twice in the same second. You can run into this when switching worktrees quickly or when building twice in the same checkout without Warm. With the [upstream fix](https://github.com/swiftlang/swift-driver/pull/2228), the Swift driver preserves the filesystem's subsecond timestamps.

You can have several worktrees open and build from each in turn using the same build checkout. For example, agents working on independent changes can each run the [project's usual test command](#use-warm-in-a-project-script) when they're ready. If two agents run tests at the same time, Warm uses a separate checkout for each so they test their own changes. Warm can [restore a saved cache](#start-a-new-checkout-with-an-existing-cache) in a fresh checkout. Once you reach the [build limit](#set-build-and-disk-limits), further runs wait for a checkout to become free.

If you built directly in your editor or terminal, the products stay where your build tool wrote them. You can start your first `warm run` from any worktree, but building the same commit can take as long as a clean build if the build checkout has nothing to reuse. To share a cache that works at a different path, declare its worktree-relative path under [`copyToNewCheckouts`](#start-a-new-checkout-with-an-existing-cache) and run `warm cache save` in the worktree where you built it.

## Return files from a build

Build products stay in the build checkout unless you ask Warm to copy them back. If `make build` writes a package to `dist`, pass the path relative to the worktree root to copy it back after a successful build.

```sh
warm run --output dist -- make build
```

Repeat `--output` for each product you need. Warm refuses to overwrite tracked files or anything you edited at the destination during the build. If you switch to a different commit while Warm is delivering products, it stops and rolls back any replacements it can safely undo.

Warm can leave an output directory in place if its contents and metadata match the build checkout. It checks modification times and ignores differences in access times because reading a file can change its access time.

If you cancel before Warm starts copying products back, your existing products stay in place. If you interrupt a delivery partway through, run `warm status`. Warm rolls back the unfinished delivery and keeps the products from any completed delivery.

On Linux, regular files and directories keep their permissions, timestamps, POSIX access control lists and user extended attributes. Cloned files belong to the user running Warm. They receive the destination's security label and have their setuid and setgid bits cleared.

On macOS, `warm run --symbols out/tool -- ./build-debug.sh` uses the Xcode Command Line Tools to return the binary with its dSYM.

To bring back edits to source files, use `--write-back`. For example, `warm run --write-back -- ./update-snapshots` copies snapshot changes back to your worktree after the command succeeds. Warm can add, edit or delete regular files without changing your Git index. If you edited the same file in your worktree during the build, Warm keeps your edit and reports the conflict. If you switch commits while Warm is applying source edits, it can ask you to return to the original commit and run `warm status` to recover them.

## Run in your own worktree

Run a watcher with `--in-place` so it can see files as you save them in your own worktree. It can stay open without holding a build checkout.

```sh
warm run --in-place -- npm run watch
```

A script that reads your branch name or staged changes needs your checkout's Git state. With `--in-place`, the script has access to that state and to your terminal. In a build checkout, Git has a detached HEAD and a separate index. To run from a different checkout or subdirectory, select it with `--from <directory>`. An in-place command in your current directory inherits Git settings such as `GIT_INDEX_FILE`, which a hook can set to select its own index. When Warm runs the command in another directory or in a build checkout, it clears inherited repository-local Git settings first.

Warm applies the selected checkout's `env` settings, so an in-place command can use the same [compiler cache](#share-a-compiler-cache-across-worktrees) as a build in the pool. The command writes to its usual output paths. Preparation steps, build profiles and build history apply only to builds in the pool.

## Use Warm in a project script

If your team uses `make test`, you can keep that command and put `warm run -- cargo test` in the recipe. You can wrap `xcodebuild` the same way in a shell script. You can still use the Xcode toolbar to build without Warm.

In an npm project you can keep `npm run build` by changing the `build` script in `package.json`. This example runs TypeScript in a checkout and returns the compiled files to `dist` in your worktree.

```json
{
  "scripts": {
    "build": "warm run --output dist -- tsc -p ."
  }
}
```

If TypeScript is a local dependency, you can [install it in the checkout](#prepare-a-build-checkout) before `tsc` runs.

## Prepare a build checkout

If a build needs installed dependencies or generated files, declare a `prepare` step in `warm.json5`. For the npm project above, the step installs the packages listed in the lockfile.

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

The first time you build in a checkout, Warm runs `npm ci` at the checkout root and checks that it produced `node_modules`. Warm reuses that installation in the same checkout. It runs `npm ci` again if a listed input changes, you edit the step or `node_modules` is missing.

If only some commands need a step, add a `when` condition to it. For example, set `when: { executable: "xcodebuild", flags: ["-workspace"] }` on the step that runs Tuist. Before an Xcode workspace build, Warm runs Tuist if the generated files need updating. You can run `swift test` in a nested package without generating the workspace, even on the first build in a checkout.

Include every input that can change the result. For example, if `npm ci` depends on a project `.npmrc`, add it to `inputs`. If Git ignores that file, also list it under `includeIgnored` so Warm copies it into the checkout. If a generator depends on the build variant, set `envInputs: ["BUILD_VARIANT"]` so Warm reruns the step when that variable changes.

If an input is a symlink to a file in the checkout and you edit that file, Warm reruns the step on the next matching build. If the link points to a directory, a missing file or a target outside the checkout, Warm reruns the step on every matching build.

Warm runs steps in order, so you can list an earlier step's output in a later step's `inputs`. Give the generator a `when` condition that matches every command that needs those files, or omit the condition. If Warm skips the generator, later steps can use an up-to-date copy of its output in the checkout. If the files are missing or need regenerating, Warm names the skipped generator and stops before the step that needs them.

When two steps produce different files in one directory, list each file as an output so Warm can reuse them independently. Steps that write to the same path can also reuse their output as long as they run in the same order. If you switch to a command that skips one of them, Warm clears the shared output before running the remaining steps. Warm may also rerun an earlier step if a later one needs an intermediate version of that output.

Warm checks that each prepared output exists. If a successful build edits a prepared file, the next build can reuse that edit while the step's inputs stay the same. After a failed build, Warm clears the old outputs the next time it uses the checkout and reruns the steps that match the new command.

Prepared files stay in the checkout. To [return one to your worktree](#return-files-from-a-build), list it under the top-level `outputs`. If you request a different file with `--output`, the prepared files remain available for the next build.

## Apply settings to a particular command

A profile lets you keep a cache relative to the directory where you run a particular command. Suppose each package in your repository has its own `.cache/objects`. With the profile below, Warm keeps `packages/client/.cache/objects` when you run `warm run -- make build` from `packages/client`.

```json5
{
  profiles: [
    {
      executable: "make",
      when: { subcommands: ["build"] },
      caches: [{ directory: ".cache/objects" }],
    },
  ],
}
```

Warm runs the command in the corresponding directory in the checkout. This profile matches `make build` because `make` is the executable after `--` and `build` is its first argument. With `sh -c 'make build'`, Warm would look for a profile for `sh`. See the [profile reference](#profiles) for script paths and other argument matches.

The [built-in profiles](profiles.json5) use the same rules. The Cargo and SwiftPM profiles recognise options that override their usual build directories, `target/` for Cargo and `.build/` for SwiftPM.

To keep an extra cache alongside those in a built-in profile, list its path relative to the worktree root under `retain` in `warm.json5`. For example, if your generator writes to `.cache/codegen` at the worktree root, you can keep that directory between builds in the same checkout.

```json5
{ retain: [".cache/codegen"] }
```

To change a built-in rule, copy the profile into the `profiles` list in `warm.json5` and edit it there. For example, remove `copyToNewCheckouts: true` from Cargo's `target` rule to keep that directory in each checkout without copying it into new ones. Your profile replaces the entire built-in profile for that executable, so include any built-in rules you want to keep.

For Xcode scheme builds, Warm supplies a DerivedData path inside the checkout if you omit one. If you pass `-clonedSourcePackagesDirPath`, keep the path stable across builds in the same checkout so Xcode can keep using its cached dependencies.

For a direct call such as `warm run -- tsc -p packages/client`, Warm reads the project's compiler settings. If you're checking types incrementally, the compiler can reuse its build info after an edit. If the compiler also emits files to a dedicated directory, Warm clears those files and the build info together when inputs change or preparation runs again.

Warm runs `tsc` on every build. If you list the inputs in `files` and use a [verified TypeScript release](crates/warm-typescript/src/releases.json), Warm can reuse the settings from a successful build in the same checkout. It verifies the compiler against checksums from the npm release. You can see whether Warm reused the settings in `warm explain`.

Warm runs `tsc --showConfig` again if the command, compiler or inputs change, if preparation runs or if it can't verify the previous build. Warm checks the settings on every build if it can't verify the compiler. The same applies if you specify `include`, let TypeScript find the files or run Node.js through a wrapper.

If `tsc --showConfig` fails or times out, run `warm explain` and look for the error under `Compiler settings`. Warm can read the output paths from `tsconfig.json` and local JSON files you name in `extends`, such as `./base.json`. Command-line options take precedence. If you omit `tsBuildInfoFile`, Warm uses TypeScript's default path.

A wrapper can change where TypeScript writes files. If Warm can't verify the compiler or resolve the settings after an inspection failure, it can clear outputs recorded for the same project. It leaves existing files alone if it has no matching record.

If a wrapper writes files to a known output directory but moves the build info, TypeScript can skip files that Warm needs to recreate. In this case, Warm clears ignored files outside the configured caches and known output directories in the build checkout before the next build.

Warm records which files TypeScript creates or changes in each output directory. If you change command-line options, Warm clears stale files from the directories you're using again. It leaves files in other directories alone and skips files another command has added or changed.

If an output is missing or has changed in the build checkout, Warm discards the build info so TypeScript can recreate the outputs. It can still reuse the compiler settings.

If TypeScript writes to `dist` and you want the compiled files back in your worktree, set `outputs: ["dist"]` in `warm.json5`. Copying the whole directory can bring back a `.js` file after you've deleted its `.ts` source, so leave `dist` out of `copyToNewCheckouts`.

For project references, `tsc --build` or a wrapper such as `warm run -- npm run build`, declare the paths to keep in `warm.json5`. Give concurrent builds separate build info files if you configure those paths yourself.

## Start a new checkout with an existing cache

A cache snapshot is a saved copy of a build cache, such as a compiler's output directory. After a successful build, Warm updates the snapshot for that checkout. When you start a build in a new checkout, Warm looks for the latest complete snapshot with the same profile and cache paths. You can use that snapshot even while Warm is saving caches from other checkouts. The copies share disk blocks until one changes. Run `warm explain` after a build to see which cache paths Warm restored.

If a build fails or you remove its checkout, Warm reclaims that checkout's older copies. If the latest snapshot came from that checkout, Warm keeps it until a newer one is available.

By default, Warm copies different parts of the cache depending on the build tool.

| Tool                | What Warm can copy into a new checkout                                                                                                                                                |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Cargo               | The target directory, including a relative path set with `--target-dir`.                                                                                                              |
| Xcode scheme builds | Compilation, module and SDK caches from DerivedData. When you reuse a checkout, Xcode also has its build products and incremental build records at their original paths.              |
| SwiftPM             | The `out/` directory under `.build/` or your custom scratch path. If you use SwiftPM's native build system, the directory layout is different and SwiftPM builds from scratch in a new checkout. |
| TypeScript          | Build info from a direct incremental type check with matching project settings. If you compile to JavaScript, the compiler starts from scratch and writes every output.               |

When Warm reuses a checkout where the last build failed, it clears incomplete products before restoring the caches selected by the command's profile and your project's `copyToNewCheckouts` setting. Warm restores TypeScript build info only in new checkouts.

If there's no snapshot, Warm can copy the cache from your worktree if the cache rule allows it. For TypeScript, Warm needs a matching snapshot because the build info depends on the project settings. If the files are missing or can't be copied safely, the tool builds from scratch.

If you run `xcodebuild -scheme App -derivedDataPath ./BuildData` from `ios/`, Xcode writes to `ios/BuildData/` in the build checkout. With `--in-place`, it writes to `ios/BuildData/` in your own worktree. When the checkout changes, Xcode may recompile files whose build records refer to the previous path.

For a custom build, put `copyToNewCheckouts: [".cache/objects"]` in `warm.json5` to give new build checkouts and editing worktrees a copy of those objects. For these paths, Warm looks for an existing cache in the source worktree first. If you built directly, run `warm cache save` in that worktree after the build to make the declared caches available to other worktrees. To keep a cache for use in the same checkout, list it under `retain` instead. For example, with `retain: ["DerivedData"]`, Xcode can reuse its files there and Warm can skip copying that directory to new checkouts.

## Share a compiler cache across worktrees

A compiler with a shared cache can reuse compilation results across parallel builds even though each checkout has its own build directory. Point the compiler at a folder under `WARM_CACHE_DIR`. Warm sets this variable to the same path for build checkouts and in-place commands across the repository.

In a shell command, `warm cache-path` prints that directory. For example, you can point Xcode's compilation cache there while keeping DerivedData in each checkout.

```sh
warm run -- xcodebuild -scheme App \
  COMPILATION_CACHE_ENABLE_CACHING=YES \
  "COMPILATION_CACHE_CAS_PATH=$(warm cache-path)/xcode" build
```

To use sccache for Rust builds, set `RUSTC_WRAPPER` to `sccache`. Before you start the sccache server, set `SCCACHE_DIR` to `${WARM_CACHE_DIR}/sccache` in the project's `env` settings so sccache keeps its files under Warm's shared directory. For more information, see the [sccache local storage settings](https://github.com/mozilla/sccache/blob/main/docs/Local.md).

For Apple's `clang-cache`, set `LLVM_CACHE_CAS_PATH` to `${WARM_CACHE_DIR}/clang` in `env`. If the compiler reports a cache miss for identical source files in different checkouts, check its path mapping. A compiler that includes absolute paths in its cache keys will use a different key for each copy.

## Set build and disk limits

By default Warm runs up to three pooled builds at once across all your repositories. To change that limit or set a free-space target, edit `~/Library/Application Support/warm/settings.json5` on macOS or `~/.local/state/warm/settings.json5` on Linux. If you've set `XDG_STATE_HOME` to an absolute path on Linux, Warm looks for `warm/settings.json5` there. If you set `WARM_HOME` to an absolute path, Warm reads `settings.json5` from there instead.

```json5
{
  maxConcurrent: 4,
  minFreeGiB: 20,
}
```

With `maxConcurrent` set to 4, up to four builds can run at once across your repositories. Warm creates checkouts as builds need them, so a series of builds can share one checkout and concurrent builds use one each. `maxConcurrent` accepts integers from 1 to 128. To give one project a lower limit, set `poolSize` in its `warm.json5` or pass `--pool-size` for one build.

When choosing a free checkout, Warm looks at the last successful build in each one. It prefers the same commit and worktree, then the same commit from another worktree, then the same worktree at a different commit. If several checkouts rank equally, Warm looks for a match on the command, working directory and files listed in the profile. For Cargo, that includes `Cargo.lock`. You can list your own files in a [custom profile](#profiles).

By default, Warm waits up to an hour if every checkout is busy or you've reached the shared build limit. If you lower the limit, builds already running can finish. Warm starts the next one when the number running falls below the new limit.

Use `warm status` to see what's running, what's queued and whether Git has locked a checkout. Pass `--wait 30` to limit the wait to 30 seconds, or `--no-wait` to fail if Warm would have to wait. If the project settings change while you wait, Warm asks you to run the command again. One exception is a path you requested with `--output`. If someone removes that path from `warm.json5` and nothing else changes, Warm proceeds with your request.

With `minFreeGiB: 20`, Warm aims to keep 20 GiB free. You can also specify a fraction of a GiB. Before each build in the pool Warm checks the repository's volume and removes the least recently used idle checkouts in that repository until it reaches the target. If it runs out of eligible checkouts, it reports the shortfall and starts the build. If cleanup needs to wait for another build to finish saving its cache, the same wait limit applies.

Free space can drop below the target during a build. You can [preview the cleanup](#inspect-builds-and-reclaim-space) to see which checkouts Warm would remove. Leaving `minFreeGiB` at its default of zero turns off automatic cleanup.

## Keep a worktree open in your editor

### Choose a path for a new worktree

You can use `warm worktree add` to create a Git worktree and build directly in it.

Use Git 2.98 or later in your terminal, editor and any other tool that accesses the worktree. Without nanosecond timestamps, Git can miss an edit that preserves a file's size and modification time.

Warm checks the version of Git on your `PATH` and the settings in both worktrees, but assumes your Git builds and filesystem support that precision. If you build Git yourself, leave `NO_NSEC` unset.

Keep the default settings for `core.trustctime` (`true`) and `core.checkStat` (`default`). To enable nanosecond comparisons, run this command once in your repository.

```sh
git config core.useNanosec true
```

Choose a path outside your worktree on the same volume. The parent directory must exist and the filesystem must support copy-on-write clones. For example, you can create `../search` on a new branch.

```sh
warm worktree add -b feature/search ../search
cd ../search
```

For an existing branch, use `warm worktree add ../search feature/search`.

Warm clones tracked files that match the requested revision. If a file differs, needs a line ending conversion or comes from another filesystem, Git checks it out instead.

Git handles the whole checkout if the repository has no commits, uses sparse checkout or has replacement objects. This also applies if you store hooks inside the new worktree or use a `post-checkout` or `post-index-change` hook.

If both worktrees list a cache under [`copyToNewCheckouts`](#start-a-new-checkout-with-an-existing-cache), Warm can copy it into the new worktree. Git shows the copied files as untracked unless the new worktree ignores them. Choose caches that work at a different path. For example, copying TypeScript's entire `dist` directory can bring back JavaScript for deleted sources.

If Warm fails after Git registers the worktree, the worktree and branch remain in place. Check `warm worktree list` and inspect the checkout before using it. When you're finished, run `warm worktree remove ../search` from the original worktree.

### Run other Git commands

Warm passes `warm clone` and all `warm worktree` subcommands except `add` directly to Git.

Use `warm git` to run any Git command, including `git worktree add` with options that Warm doesn't support. For example, `warm git status` shows changes in your worktree. `warm status` shows Warm's builds and checkouts.

### Reuse a managed editing worktree

To start editing on a new branch at the current commit, use `cd` with the path returned by `warm acquire`.

```sh
cd "$(warm acquire -b feature/search)"
```

From there you can use `warm run -- <command>` without a `warm.json5` file. Warm can reuse the build checkout from your last run. If it's busy, Warm can use another from the [shared pool](#set-build-and-disk-limits) or wait for one to become free.

For example, you can run `warm run -- xcodebuild -scheme App build` without passing `-derivedDataPath`. Warm supplies a path inside the build checkout, so Xcode can find its previous products when Warm reuses that checkout.

If you prefer to build directly in the editing worktree, `warm acquire` can copy a cache from your last direct build into a fresh worktree. Choose a cache that works at a different path. List it under [`copyToNewCheckouts` in `warm.json5`](#start-a-new-checkout-with-an-existing-cache), relative to the worktree root, and commit the configuration before you create the branch. To save that cache for another worktree later, run `warm cache save` after a successful build.

For an existing branch, use `warm acquire feature/search`. If Warm creates the checkout but can't clone the cache, it prints the checkout path in the error message. Running `warm acquire feature/search` again gives you that path without another attempt to copy the cache.

If you build directly in your editor, declare the caches you want to keep when you switch branches. For Cargo, you could use `retain: ["target"]`.

Once you've committed your changes, close the editor and stop any watchers before running `warm release` in the managed checkout. You can also run `warm release feature/search` from another worktree. Warm checks for local changes and unfinished Git operations before freeing the checkout for another branch. You can check out your branch again later.

## Review changes to build and test commands

If CI runs `make test`, someone editing the Makefile or its scripts can change which tests CI runs. To review those files alongside `warm.json5`, compare your worktree with the branch you intend to merge into.

```sh
warm review --base main Makefile scripts/tests
```

The diff includes uncommitted edits and new files that Git doesn't ignore. To review the same paths each time, set `verificationFiles: ["Makefile", "scripts/tests"]` in the base branch's `warm.json5` and run `warm review --base main`. Warm reads the list from the base, so you'll see changes to a file even if someone removes it from the list on their branch. You can pass extra paths relative to the worktree root.

If the base commit stores `warm.json5` as a symlink, Warm follows it within that commit and includes the link target in the diff. In a sparse checkout, Warm uses Git's index to compare files outside your checkout with the base.

## Inspect builds and reclaim space

If a build in the pool did more work than you expected, run `warm explain` to see which checkout Warm used and which build paths it kept or cleared. If the checkout has a record of a successful build, the report also names the previous branch or commit.

The report shows how many files Warm copied and how many it reused. Reused files keep their timestamps so the build tool can recognise them as unchanged. You can also see why Warm reran each preparation step. If the build profile defines messages for cache hits and misses, the report includes those counts.

Run `warm explain --json` to see how long queuing, syncing, building and delivering outputs took. `restoreMs` is the time in milliseconds that Warm spent restoring caches during checkout synchronisation. The `reuse.restoredCaches` list shows the cache paths Warm copied into the checkout.

To find output from one of the last ten builds in the pool, run `warm history`. Warm normally records a log and rewrites source paths in diagnostics so you can open the files in your worktree. For binary output, use `warm run --raw` to pass the output through unchanged and skip the log. If a command opens `/dev/tty` for a password or an interactive prompt, run it in your own worktree with `warm run --in-place`.

To find the build directories themselves, run `warm pool list` from any worktree. For a main checkout at `~/Projects/App`, Warm keeps them under `~/Projects/.warm/App-<hash>/` and names them `build-1`, `build-2` and so on. If you've moved the repository, `warm doctor` can identify checkouts left at the old location.

Use `--sizes` to see the size of each checkout. The second command previews which checkouts Warm would remove if you kept the most recently used one.

```sh
warm pool list --sizes
warm pool prune --keep 1 --dry-run
```

On APFS, files in different checkouts can [share disk blocks](https://developer.apple.com/documentation/foundation/about-apple-file-system#Clones-Reduce-the-Cost-of-Copying), so deleting a checkout may free less space than its listed size. Omit `--dry-run` to remove the checkouts in the preview.

Use `warm prune --dry-run` to see what a broader cleanup would remove, including released editing worktrees and cache snapshots. Both prune commands keep the shared compiler cache.

To preview cleanup for a [free-space target](#set-build-and-disk-limits), run `warm pool prune --min-free-gib 20 --dry-run`. Warm lists candidates in the order it would remove them. During cleanup it measures the free space after each removal and stops when it reaches the target.

## Configuration reference

Put project settings in a JSON5 object in `warm.json5` at the root of your worktree. Limits that apply across repositories belong in your [user settings](#set-build-and-disk-limits). Run `warm doctor` to check both files.

### Project settings

All project fields are optional. Write paths relative to the worktree root. For `prepare.inputs` you can also use globs.

| Field                   | Value                               | When to use it                                                                                                                                                               |
| ----------------------- | ----------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `retain`                | List of paths                       | Keep build products in the checkout across source edits.                                                                                                                     |
| `copyToNewCheckouts`    | List of paths                       | Give new checkouts a copy of a cache that works at a different path.                                                                                                         |
| `outputs`               | List of paths                       | Copy products back to your worktree after a successful build in the pool. Warm clears these products in the checkout when the build inputs change. Add a path for one build with `--output`. |
| `resetOnRevisionChange` | List of paths                       | Clear products when a checkout's inputs change or an editing worktree moves to another revision.                                                                             |
| `includeIgnored`        | List of paths                       | Copy files or directories into the checkout even if Git ignores them.                                                                                                        |
| `prepare`               | List of [steps](#preparation-steps) | Install dependencies or generate files before a build in the pool. Warm checks each step in order.                                                                           |
| `env`                   | Object with string values           | Set variables for preparation and builds, including in-place commands. Use `${WARM_CACHE_DIR}` in a value for the repository's shared cache directory.                       |
| `poolSize`              | Integer from 1 to 128               | Set a separate checkout limit for this repository. The default is the value of `maxConcurrent` in your user settings.                                                       |
| `profiles`              | List of [profiles](#profiles)       | Apply settings to particular commands. A project profile replaces the whole built-in profile for the same executable.                                                        |
| `builtinProfiles`       | Boolean                             | Set to `false` to turn off the [built-in profiles](profiles.json5).                                                                                                          |
| `verificationFiles`     | List of paths                       | Include these paths alongside `warm.json5` in `warm review`. Warm reads the list from the base revision.                                                                     |

Use untracked paths for build products. If a generator writes to `codegen/out` and updates those files when its inputs change, `retain: ["codegen/out"]` lets it skip that work after an unrelated edit.

A path you copy into the checkout with `includeIgnored` can't also be a path you retain, reset or return. The same restriction applies if one directory contains the other.

Keep paths to reset separate from retained paths, including caches in `copyToNewCheckouts` and outputs from preparation steps. You can return a product from a path you retain. Warm clears any path listed in `outputs` when the checkout's inputs change.

### Preparation steps

A preparation step runs from the checkout root and needs a command, at least one input to watch and at least one output. The [`npm ci` example](#prepare-a-build-checkout) shows how those fields fit together.

| Field       | Value                                                                                                                              |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `run`       | The executable followed by its arguments, such as `["npm", "ci"]`. Invoke a shell explicitly if you need shell syntax.             |
| `when`      | Selects the build commands that need this step. Omit it to check the step on every build in the pool.                              |
| `inputs`    | A list of file paths or globs such as `"specs/**/*.txt"`. You can include outputs from an earlier step.                            |
| `envInputs` | Names of environment variables to watch.                                                                                           |
| `outputs`   | Paths the command must produce. Warm reruns the step if any are missing. To copy one back, list it in the project's `outputs` too. |

In `when`, set `executable` to a command name or a project script such as `"./tools/build"`. You can narrow the match with the same `subcommands`, `skipFirstPrefix` and `flags` conditions used by [profiles](#profiles). Warm matches the command you pass to `warm run` before it adds any profile options. If Warm skips a step, it keeps the saved inputs for the next matching build.

### Profiles

Each entry in `profiles` names a different executable, as in the [Make example](#apply-settings-to-a-particular-command). All other fields are optional.

| Field            | What it does                                                                                                                                                                                                            |
| ---------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `executable`     | Use a command name such as `"cargo"` or a script path from the worktree root such as `"./tools/build"`.                                                                                                                 |
| `when`           | Limits cache rules and compiler inspection to calls that meet all the conditions below. Omit it to match every call.                                                                                                    |
| `caches`         | Lists [cache rules](#profile-cache-rules) in the order Warm should apply them.                                                                                                                                          |
| `compiler`       | Use `"typescript"` to discover cache paths for direct `tsc` builds.                                                                                                                                                     |
| `checkoutInputs` | List files relative to the repository root. To break a tie between checkouts, Warm compares the contents of these files, the command and the working directory with those from each checkout's last successful build. Use `[]` to compare only the command and directory. |
| `remarks`        | Give the exact lines to count in `warm explain`, such as `{ hit: "Cache hit", miss: "Cache miss" }`. Counts are independent of `when` and unavailable in raw mode.                                                      |

If the executable path matches a project script exactly, Warm uses that script's profile first. Warm can also match an absolute path by file name or use the `tsc` profile for a local `node_modules/.bin/tsc`.

The `when` conditions match arguments before the tool's first `--` and are case-sensitive.

| Field in `when`   | What to match                                                                                                                                         |
| ----------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `subcommands`     | A list of names. The first argument must match one of them.                                                                                           |
| `skipFirstPrefix` | With `subcommands`, skip the first argument if it starts with this prefix. With `"+"`, Warm skips `+nightly` in `cargo +nightly build` and matches `build`. |
| `flags`           | A list of option names. Each must appear as a separate argument.                                                                                      |

### Profile cache rules

Use `directory` for a default cache path and `from` to read a path from an option or environment variable. A rule needs at least one of the two. With this rule, Warm keeps `.cache` unless you pass a different path with `--cache-dir`.

```json5
{ directory: ".cache", from: [{ option: "--cache-dir" }] }
```

| Field                | What it does                                                                                                                                                                                         |
| -------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `directory`          | Names a default directory relative to the command's working directory. With `manifest`, the default is relative to the directory containing that file.                                               |
| `from`               | Lists path sources in priority order. Each entry names one option or environment variable, such as `{ option: "--target-dir" }` or `{ env: "CARGO_TARGET_DIR" }`. Warm uses the first defined value. |
| `addOption`          | Ask Warm to pass an option such as `-derivedDataPath` when it retains the default directory. Use with `directory` alone or with `from`. An explicit value for the option takes precedence over `from`. |
| `ignoreContains`     | If a path contains this text, Warm skips it. For example, the Cargo profile uses `"{"` for paths that Cargo expands itself.                                                                          |
| `copyToNewCheckouts` | Use `true` for the whole cache, `["products"]` for named paths or `"entries"` to copy its top-level entries independently. Omit it to keep the cache in its original checkout.                       |
| `manifest`           | Use the fields below to find a project file. Warm resolves the default `directory` relative to that file's parent directory.                                                                         |

With `copyToNewCheckouts: "entries"`, Warm copies each top-level entry separately. It skips an entry if it contains Git metadata or a symlink that points outside the entry. To keep a location-dependent database in its original checkout, use `copyToNewCheckouts: { entriesExcept: ["build/db"] }`. List paths relative to the cache directory. Warm can copy the other files alongside the database into a new checkout.

Warm reads both `--name value` and `--name=value` and uses the last occurrence before the tool's `--`. Supply paths relative to the working directory. Warm ignores absolute paths and skips any cache path that conflicts with source files or project settings.

| Field in `manifest` | What it does                                                                                                                    |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `name`              | The required file name, such as `"Package.swift"`. Warm looks in the working directory and its parents up to the worktree root. |
| `locationOption`    | Give one option name, such as `"--package-path"`, or its accepted spellings, such as `["--manifest-path", "-m"]`. If you pass an absolute path, Warm skips the manifest search. |
| `locationKind`      | By default `locationOption` points to a `"directory"`. Use `"file"` to start in the named file's parent directory.              |
| `search`            | Use `"nearest"` (the default) for the closest matching manifest or `"all"` for every match up to the worktree root.             |

Warm uses the last matching manifest option before the tool's `--`. A short alias in a list can take its value directly, so Cargo's `-m tools/Cargo.toml` and `-mtools/Cargo.toml` select the same manifest. Pass the alias separately from other flags.

## Development

To build Warm, use Rust 1.101.0 or later and install the Xcode Command Line Tools if you're on macOS. If you use rustup, it installs rustfmt and Clippy for you.

The integration tests use Swift 6 or later, Cargo, Git 2.98 or later with nanosecond support, npm, Clang and Expect. The worktree tests enable nanosecond comparisons in their own repositories. On Linux, install `getfacl` and `setfacl` and point `TMPDIR` at a writable directory on a filesystem that supports reflinks and POSIX access control lists (ACLs). For the TypeScript tests, put `tsc` from TypeScript 7.0.2 on your `PATH` or set `WARM_TEST_TSC` to its absolute path. CI installs the compiler in a temporary tools directory.

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets --all-features -- -D warnings
cargo test --locked
```

Use `cargo fmt --all` to format an edit and `cargo check --all-targets` to type-check it. Run `cargo build --locked --release --bin warm` to build the release executable at `target/release/warm`.

To install the executable from your checkout, run `cargo install --locked --path .`.

For command-line help, run `warm --help` or `warm run --help`. If you're writing a tool that needs to look up command or option names, `warm commands --json` returns them as JSON.
