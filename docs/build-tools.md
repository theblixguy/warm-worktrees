# Build tools and caches

Your build tool can find its previous products at the same paths when Warm reuses a build checkout. If that checkout is busy, Warm can [restore a saved cache](#start-a-new-checkout-with-an-existing-cache) in a new one. The [built-in profiles](../profiles.json5) specify which files to copy for each command.

| Tool                | What Warm can copy into a new checkout                                                                                                                                                |
| ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Cargo               | Warm keeps the target directory in its original checkout, even if you specify a relative path with `--target-dir`.                                                                    |
| Xcode scheme builds | Compilation, module and SDK caches from DerivedData. When you reuse a checkout, Xcode also has its build products and incremental build records at their original paths.              |
| SwiftPM             | Compilation, module and SDK caches in `.build/out/` or in `out/` under your custom scratch path. SwiftPM's native build system uses a different layout and starts from scratch.       |
| TypeScript          | Build info from a direct incremental type check with matching project settings. If you compile to JavaScript, the compiler starts from scratch and writes every output.               |

## Cargo and SwiftPM

Cargo normally writes to `target/` and SwiftPM to `.build/`. Warm also recognises options such as Cargo's `--target-dir` and SwiftPM's `--scratch-path` if you prefer to use a different directory.

If Git lists untracked files in either directory, Warm treats them as source files. When the directory contains only untracked build products, you can add it to `.gitignore` to use the built-in cache rules or [list it under `retain`](configuration.md#project-settings) to keep it in the same checkout.

Some Rust dependencies read files from the original target directory at runtime. If your program works after you move that directory, you can [override the Cargo profile](configuration.md#apply-settings-to-a-particular-command) and add `copyToNewCheckouts: true` to the rule with `directory: "target"`.

On Linux with Swift 6.2.4, 6.4.2 or 6.4.3, SwiftPM can reuse an old object file if the source changes twice in the same second. This can happen if you switch worktrees quickly or build twice in the same checkout without Warm. The [upstream fix](https://github.com/swiftlang/swift-driver/pull/2228) preserves the filesystem's subsecond timestamps.

## Xcode

For a scheme build such as `warm run -- xcodebuild -scheme App build`, Warm supplies a DerivedData path inside the build checkout. You can choose another path with `-derivedDataPath`.

For example, if you pass `-derivedDataPath ./BuildData` from `ios/`, Xcode writes to `ios/BuildData/` in the build checkout. With `--in-place`, it writes to the same relative path in your own worktree.

Xcode may recompile files when a build record refers to a previous checkout. If you use `-clonedSourcePackagesDirPath`, keep the path stable across builds in the same checkout so Xcode can reuse its dependencies.

You can see which caches Warm restored in `warm explain`. Xcode can save time with a copy of the SDK stat cache even when the compiler reports no cache hits.

## TypeScript

Warm reads your project's compiler settings when you call `tsc` directly, as in `warm run -- tsc -p packages/client`. For an incremental type check, TypeScript can reuse its build info after an edit.

If TypeScript also writes files to a dedicated directory, Warm clears those files and the build info together when inputs change or a preparation step runs again. To copy the compiled files back to your worktree, list that directory under `outputs` in `warm.json5`. For example, use `outputs: ["dist"]` if TypeScript writes to `dist`.

For project references, `tsc --build` or a wrapper such as `warm run -- npm run build`, [declare the paths to keep](configuration.md#project-settings) in `warm.json5`. Give concurrent builds separate build info files if you configure the paths yourself.

### Compiler settings

Warm runs `tsc` on every build, but it can reuse the compiler settings from a successful build in the same checkout. This requires an explicit list of inputs in `files` and a compiler that matches one of the [npm release checksums](https://github.com/theblixguy/warm-worktrees/blob/main/crates/warm-typescript/src/releases.json).

Warm checks the settings again with `tsc --showConfig` when the command, compiler or inputs change. It also repeats this check after a preparation step runs or if it can't verify the previous build.

If you use `include`, let TypeScript find the files or run Node.js through a wrapper, Warm checks the settings on every build. The same applies if it can't verify the compiler.

You can see whether Warm reused the settings in `warm explain`. If `tsc --showConfig` fails or times out, the error appears under `Compiler settings`. Warm can then read the output paths from `tsconfig.json` and local JSON files you name in `extends`, such as `./base.json`. Command-line options take precedence. If you omit `tsBuildInfoFile`, Warm uses TypeScript's default path.

### Outputs

Warm records the files TypeScript creates or changes in each output directory. When you change command-line options, Warm clears stale files from the directories the new command uses. It leaves other directories alone and skips files another command has added or changed.

If an output changes or disappears from the build checkout, Warm discards the build info so TypeScript can recreate the outputs. The compiler settings can remain valid even when the build info is out of date.

### Wrappers and failed inspections

A wrapper can change where TypeScript writes files. If inspection fails and Warm can't verify the compiler or resolve the settings, it can clear outputs it recorded for the same project. Without a matching record, Warm leaves existing files alone.

A wrapper can also move the build info without changing the output directory. TypeScript might then skip files that Warm needs to recreate. In this case Warm clears ignored files outside the configured caches and known output directories in the build checkout before the next build.

## Start a new checkout with an existing cache

After a successful build, Warm saves a snapshot of the caches selected for that checkout. The snapshot shares disk blocks with the original files until one copy changes.

For a new checkout, Warm looks for the latest complete snapshot with the same profile and cache paths. You can use that snapshot without waiting for another build to finish saving its cache.

If the snapshot is missing, Warm can copy a profile cache from your worktree when the rule allows it. For [paths you list in `copyToNewCheckouts`](configuration.md#start-a-new-checkout-with-an-existing-cache), Warm checks your worktree first. TypeScript needs a matching snapshot because its build info depends on the project settings.

Without a usable copy, your tool builds from scratch. You can check which paths Warm restored with `warm explain`.

If a build fails, Warm clears incomplete products the next time it uses that checkout and restores the caches selected by the command's profile and your project's `copyToNewCheckouts` setting. Warm restores TypeScript build info only in new checkouts.

After a failed build or the removal of a checkout, Warm reclaims older snapshots from that checkout. It keeps the latest complete snapshot until a newer one is available.

## Share a compiler cache across worktrees

If your compiler supports a shared cache, you can reuse compilation results across parallel builds without a separate copy of the cache in each checkout. Warm sets `WARM_CACHE_DIR` to the same path for all build checkouts and in-place commands in the repository.

You can get that path in a shell script with `warm cache-path`. For example, you can share Xcode's compilation cache and keep a separate DerivedData directory in each checkout.

```sh
warm run -- xcodebuild -scheme App \
  COMPILATION_CACHE_ENABLE_CACHING=YES \
  "COMPILATION_CACHE_CAS_PATH=$(warm cache-path)/xcode" build
```

To use sccache for Rust builds, set `RUSTC_WRAPPER` to `sccache`. Before you start the sccache server, set `SCCACHE_DIR` to `${WARM_CACHE_DIR}/sccache` in the project's `env` settings so sccache keeps its files under Warm's shared directory. For more information, see the [sccache local storage settings](https://github.com/mozilla/sccache/blob/main/docs/Local.md).

For Apple's `clang-cache`, set `LLVM_CACHE_CAS_PATH` to `${WARM_CACHE_DIR}/clang` in `env`. If the compiler reports a cache miss for identical source files in different checkouts, check its path mapping. A compiler that includes absolute paths in its cache keys will use a different key for each copy.
