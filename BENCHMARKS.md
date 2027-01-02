# Warm benchmarks

We benchmarked a release build of Warm on an M3 Max Mac with a dedicated APFS volume. The times are averages from [three runs per scenario](bench/results/release-builds.json), and we checked that each build produced the expected output for its worktree.

## Builds across worktrees

We built the project from scratch in worktree A, then edited a file and ran the build again. When we switched to worktree B, Warm could reuse the build checkout and its previous output. For worktree C we temporarily locked the existing build checkouts so we could time the first build in a new one. The times include checkout preparation, the build itself and the time to copy back any requested outputs.

The results for fresh checkouts reflect the cache settings we used for these runs. Warm copied Cargo's `target/` and SwiftPM's `.build/out/` into each new checkout. With the [current defaults](docs/build-tools.md), Warm keeps `target/` in its original checkout and copies only the compiler and SDK caches from `.build/out/`.

| Project | From scratch | Edit in A | Switch to B | Fresh checkout for C |
| --- | ---: | ---: | ---: | ---: |
| Firefox for iOS | 178.02 s | 35.40 s | 36.33 s | 177.37 s |
| SwiftSyntax | 12.90 s | 3.64 s | 3.04 s | 11.40 s |
| ripgrep | 4.32 s | 1.33 s | 1.29 s | 2.35 s |
| VS Code | 23.98 s | 2.10 s | 2.79 s | 21.76 s |
| VS Code with restored output caches | 26.11 s | 4.77 s | 3.44 s | 19.72 s |
| AEPServices | 6.92 s | 2.42 s | 2.46 s | 6.47 s |
| Ninja | 1.00 s | 0.37 s | 0.39 s | 0.96 s |

When we [rebuilt VS Code without edits](bench/results/upstream/vscode-unchanged.json), Warm reused all 21,926 input files. Across three runs the build took 1.37 s on average, including 498 ms to synchronise the checkout and 691 ms to run the command.

## Three builds at once

We started builds in three worktrees at once and measured the time until the last build finished. For the first batch, Warm reused one build checkout and created two more. After the next round of edits, it could reuse all three.

| Project | Two new checkouts | Three reused checkouts |
| --- | ---: | ---: |
| Firefox for iOS | 238.12 s | 51.40 s |
| SwiftSyntax | 16.24 s | 3.41 s |
| ripgrep | 2.75 s | 1.53 s |
| VS Code | 27.31 s | 2.89 s |
| VS Code with restored output caches | 28.58 s | 6.93 s |
| AEPServices | 8.36 s | 3.07 s |
| Ninja | 1.48 s | 0.38 s |
| AEPServices with shared cache | 5.58 s | 3.58 s |

For AEPServices we also raised the build limit to four. With a different edit in each worktree, the four builds took 9.73 s on average when run one at a time and 3.45 s when run together.

## SwiftPM builds

A small Swift executable took 5.70 s to build from scratch and 1.66 s to rebuild without edits. After we edited the source, the build took 2.14 s. When we switched worktrees and reused the build checkout, it took 2.16 s.

## Cache reuse in fresh checkouts

With Warm's default Xcode profile, rebuilding after an edit took 2.77 s in a fresh checkout.

The TypeScript compiler took 0.72 s to check types with an empty cache and 0.61 s when we restored its build info. In a separate test, we copied the whole output directory and found a JavaScript file from a TypeScript source file we'd deleted. The [cache policy results](bench/results/cache-copy-scenarios.json) list the paths restored in each case and whether any obsolete output remained.

## Run the benchmarks

To repeat the SwiftPM and cache-copy benchmarks, build Warm in release mode. Pass the mount point of an idle APFS volume to measure disk use. The cache-copy benchmark also needs the path to `tsc` to check types and compile TypeScript to JavaScript.

```sh
cargo build --release --locked --bin warm
cargo run --release --locked --example benchmark -- --runs 3 --disk-volume /Volumes/WarmBenchmark
cargo run --release --locked --example cache_copy_benchmark -- --runs 3 --disk-volume /Volumes/WarmBenchmark --tsc /path/to/tsc
```

You can find the build commands, toolchain versions and disk measurements for the direct and Warm builds in the [project reports](bench/results).
