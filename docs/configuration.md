# Warm configuration

You can add project settings to `warm.json5` at the root of your worktree. For example, if your generator writes to `.cache/codegen`, use `retain` to keep that directory between builds in the same checkout. This works alongside the [built-in profiles](../profiles.json5).

```json5
{ retain: [".cache/codegen"] }
```

If you want to [copy the cache to a new checkout](#start-a-new-checkout-with-an-existing-cache), use `copyToNewCheckouts` instead. To [return a product to your worktree](../GUIDE.md#return-files-from-a-build) after each successful build, list it under `outputs`.

Limits that apply across repositories belong in your [user settings](#set-build-and-disk-limits). You can check both files with `warm doctor`.

## Project settings

All project fields are optional. Specify paths relative to the worktree root unless a profile rule uses the command's working directory or a manifest. You can also use globs in `prepare.inputs`.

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
| `builtinProfiles`       | Boolean                             | Set to `false` to turn off the [built-in profiles](../profiles.json5).                                                                                                          |
| `verificationFiles`     | List of paths                       | Include these paths alongside `warm.json5` in `warm review`. Warm reads the list from the base revision.                                                                     |

### Paths and environment variables

Use untracked paths for build products. Warm keeps the paths in `retain` and `copyToNewCheckouts` between builds, along with the outputs of preparation steps. Keep them separate from paths in `resetOnRevisionChange`. This restriction also applies when one directory contains the other.

If you use `includeIgnored` to copy a file or directory into the checkout, keep it separate from any path you retain, reset or return to your worktree.

You can return a product from a directory you retain. Warm clears the requested product when the checkout's inputs change and skips any cache entry that would restore an old copy. For example, if you list `dist` in `copyToNewCheckouts` and pass `--output dist/app.js`, Warm skips the whole directory.

Warm sets `PWD` and `WARM_CACHE_DIR` for each command, so leave them out of `env`. Variable names can't be empty or contain `=`, and neither names nor values can contain a null byte.

## Preparation steps

You can use a preparation step to install dependencies or generate files before a build, as in the [`npm ci` example](../GUIDE.md#prepare-a-build-checkout). Each step runs from the checkout root and needs a command, at least one file or environment variable to watch and at least one output.

| Field       | Value                                                                                                                              |
| ----------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| `run`       | The executable followed by its arguments, such as `["npm", "ci"]`. Invoke a shell explicitly if you need shell syntax.             |
| `when`      | Selects the build commands that need this step. Omit it to check the step on every build in the pool.                              |
| `inputs`    | A list of file paths or globs such as `"specs/**/*.txt"`. You can include outputs from an earlier step.                            |
| `envInputs` | Names of environment variables to watch.                                                                                           |
| `outputs`   | Paths the command must produce. Warm reruns the step if any are missing. To copy one back, list it in the project's `outputs` too. |

### When a step runs again

Warm repeats a step if an input changes or an output is missing. In the npm example, an edit to a build profile alone won't trigger another install. If you add `warm.json5` to `inputs`, Warm runs `npm ci` whenever you edit that file.

Include every input that can affect the result. For example, if `npm ci` depends on a project `.npmrc`, add it to `inputs`. If Git ignores the file, list it under `includeIgnored` too so Warm copies it into the checkout.

You can also watch environment variables. For a generator that depends on the build variant, set `envInputs: ["BUILD_VARIANT"]`.

For a symlink to a file in the checkout, Warm checks the target file for changes. A link to a directory, a missing file or a target outside the checkout causes the step to run on every matching build.

A successful build can edit a prepared file and the next build can reuse that edit if the inputs stay the same. After a failed build, Warm clears the old outputs the next time it uses the checkout and repeats the steps that match the new command.

### Choose which commands need a step

If you use Tuist to generate an Xcode workspace, you can limit the Tuist step to workspace builds with `when: { executable: "xcodebuild", flags: ["-workspace"] }`. Warm then runs Tuist before `xcodebuild -workspace` if the generated files need an update. You can run `swift test` in a nested package without a copy of the workspace.

Set `executable` to a command name or a project script such as `"./tools/build"`. You can narrow the match with the same `subcommands`, `skipFirstPrefix` and `flags` conditions as in a [profile](#profiles). Warm checks the arguments you pass to `warm run` before it adds any profile options and keeps the saved inputs of skipped steps for the next matching build.

### Use files from an earlier step

Warm runs steps in order, so you can list a generator's output in a later step's `inputs`. If the generator has a `when` condition, make sure it matches every command that needs those files. A later step can use an up-to-date copy even if Warm skips the generator. If the files are missing or out of date, Warm names the skipped generator and stops before the step that needs them.

If two steps produce different files in one directory, list each file as an output so Warm can reuse them independently. Steps that write to the same path can reuse their output if they run in the same order. When a command skips one of those steps, Warm clears the shared output first. It may also repeat an earlier step if a later one needs an intermediate version of that output.

To [return a prepared file to your worktree](../GUIDE.md#return-files-from-a-build), list it under the top-level `outputs`. If you request a different file with `--output`, the prepared files remain available for the next build.

## Apply settings to a particular command

You can use a profile when the cache path depends on where you run a command. For example, if each package has its own `.cache/objects` directory, this profile lets Warm keep the right one for each `make build`.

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

When you run `warm run -- make build` from `packages/client`, Warm runs `make` in the corresponding directory in the checkout and keeps `packages/client/.cache/objects`. The profile matches because `make` is the executable after `--` and `build` is its first argument. If you wrap the command in `sh -c 'make build'`, Warm looks for a profile for `sh`.

A project profile replaces the entire [built-in profile](../profiles.json5) for the same executable. If you want to change one rule, copy the profile into the `profiles` list in `warm.json5` and edit it there.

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

Warm looks for an exact match on the path to a project script first. It can also match an absolute path by file name or use the `tsc` profile for a local `node_modules/.bin/tsc`.

You can change `remarks` or `checkoutInputs` without losing the build cache.

The `when` conditions match arguments before the tool's first `--` and are case-sensitive.

| Field in `when`   | What to match                                                                                                                                         |
| ----------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------- |
| `subcommands`     | A list of names. The first argument must match one of them.                                                                                           |
| `skipFirstPrefix` | With `subcommands`, skip the first argument if it starts with this prefix. With `"+"`, Warm skips `+nightly` in `cargo +nightly build` and matches `build`. |
| `flags`           | A list of option names. Each must appear as a separate argument.                                                                                      |

### Profile cache rules

A cache rule needs a default `directory`, a path source in `from` or both. For example, you can keep `.cache` by default and let the caller choose another directory with `--cache-dir`.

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

Warm reads both `--name value` and `--name=value` and uses the last occurrence before the tool's `--`. Specify paths relative to the working directory. Warm ignores absolute paths and skips any cache path that conflicts with source files or project settings.

To copy each top-level entry separately, set `copyToNewCheckouts: "entries"`. Warm skips an entry if it contains Git metadata or a symlink that points outside the entry.

If a database depends on its original path, you can leave it in place and copy the other files with `copyToNewCheckouts: { entriesExcept: ["build/db"] }`. List the paths to exclude relative to the cache directory.

### Find the project manifest

If each package has its own manifest, use `manifest` to find the package root. Warm then looks for the default cache directory there, even if you run the command from a subdirectory.

| Field in `manifest` | What it does                                                                                                                    |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------- |
| `name`              | The required file name, such as `"Package.swift"`. Warm looks in the working directory and its parents up to the worktree root. |
| `locationOption`    | Give one option name, such as `"--package-path"`, or its accepted spellings, such as `["--manifest-path", "-m"]`. If you pass an absolute path, Warm skips the manifest search. |
| `locationKind`      | By default `locationOption` points to a `"directory"`. Use `"file"` to start in the named file's parent directory.              |
| `search`            | Use `"nearest"` (the default) for the closest matching manifest or `"all"` for every match up to the worktree root.             |

Warm uses the last matching manifest option before the tool's `--`. A short alias in a list can take its value directly, so Cargo's `-m tools/Cargo.toml` and `-mtools/Cargo.toml` select the same manifest. Pass the alias separately from other flags.

## Start a new checkout with an existing cache

You can give a new build checkout or editing worktree a copy of the generator's cache from the [first example](#warm-configuration). If the generator can reuse its files at a different path, replace `retain` with `copyToNewCheckouts` in `warm.json5`.

```json5
{ copyToNewCheckouts: [".cache/codegen"] }
```

For paths you list here, Warm first looks in the source worktree and then checks for a saved copy. If you build directly in your worktree, run `warm cache save` there after a successful build to make the cache available to other worktrees.

For `warm acquire` and `warm worktree add`, commit the configuration before you create the branch so both worktrees list the cache. Git shows the copied files as untracked unless the new worktree ignores them. Avoid directories that can contain obsolete products. For example, a copy of TypeScript's `dist` directory can include JavaScript for a source file you deleted.

For builds in the pool, some [built-in profiles](build-tools.md) copy caches automatically. If you run Xcode scheme builds from the worktree root and want to keep the default DerivedData directory in its original checkout, set `retain: ["DerivedData"]`.

## Set build and disk limits

By default, Warm runs up to three builds at once across your repositories. You can change the limit in your user settings and specify how much disk space to keep free.

On macOS, edit `~/Library/Application Support/warm/settings.json5`. On Linux, the default is `~/.local/state/warm/settings.json5`. If you set `XDG_STATE_HOME` to an absolute path on Linux, Warm looks for `warm/settings.json5` there. On either platform, you can set `WARM_HOME` to an absolute path to use the `settings.json5` file in that directory instead.

For example, these settings allow up to four builds at once and tell Warm to aim for 20 GiB of free space.

```json5
{
  maxConcurrent: 4,
  minFreeGiB: 20,
}
```

### Limit concurrent builds

You can set `maxConcurrent` to any integer from 1 to 128. To give one project a lower limit, set `poolSize` in its `warm.json5` or pass `--pool-size` for one build. If you lower the limit during a build, active commands can finish. Warm starts the next build once the number of active builds falls below the limit.

When every checkout is busy or you've reached the shared limit, Warm waits up to an hour by default. Run `warm status` to see active builds, queued commands and any checkouts Git has locked. You can limit the wait to 30 seconds with `warm run --wait 30 -- cargo test` or use `--no-wait` to fail immediately if the build would have to wait.

If the project settings change while you wait, Warm asks you to run the command again. One exception is a path you specify with `--output`. If someone removes that path from `warm.json5` and nothing else changes, Warm honours your command-line request.

### Keep disk space free

With `minFreeGiB: 20`, Warm checks the repository's volume before each build in the pool. If less than 20 GiB is free, it removes the repository's least recently used idle checkouts first. You can preview the order of removal with `warm pool prune --min-free-gib 20 --dry-run`.

Warm checks the free space after each removal and stops once it reaches the target. If cleanup has to wait for another build to save its cache, the [build wait limit](#limit-concurrent-builds) applies. If Warm runs out of eligible checkouts, it reports the shortfall and starts the build.

Free space can fall below the target during a build. You can specify a fraction of a GiB or leave `minFreeGiB` at its default of zero to turn off automatic cleanup.

## Review changes to build and test commands

If CI runs `make test`, edits to the Makefile or its scripts can affect which tests run. You can review those files alongside `warm.json5` in a single diff against the branch you intend to merge into.

```sh
warm review --base main Makefile scripts/tests
```

The diff includes uncommitted edits and new files that Git doesn't ignore. To review the same paths each time, set `verificationFiles: ["Makefile", "scripts/tests"]` in the base branch's `warm.json5` and run `warm review --base main`. Warm reads the list from the base, so you'll see changes to a file even if someone removes it from the list on their branch. You can pass extra paths relative to the worktree root.

If the base commit stores `warm.json5` as a symlink, Warm follows it within that commit and includes the link target in the diff. In a sparse checkout, Warm uses Git's index to compare files outside your checkout with the base.
