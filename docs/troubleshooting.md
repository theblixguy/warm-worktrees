# Troubleshooting Warm

## A build did more work than expected

Run `warm explain` after the build. If Warm reused a checkout, look for the branch or commit from its last successful build. The report shows which paths Warm kept or cleared and why it repeated any preparation steps.

If Warm used a different checkout, check `warm status` for other builds or a Git lock on the checkout you expected. Warm prefers a free checkout that last built the same commit in the same worktree. Its next choice is the same commit from another worktree, followed by the same worktree at a different commit.

To break a tie, Warm compares the command, working directory and files listed in the [build profile](configuration.md#profiles). For Cargo, that includes `Cargo.lock`.

### Check the cache paths

In `warm explain`, the `Source files` counts show how many files Warm copied and how many it reused. The files it reused keep their timestamps so your build tool can recognise them as unchanged.

If `Skipped cache` says that `target` overlaps a source file, check which files Git tracks or lists as untracked in that directory. When it contains only untracked build products, you can add it to `.gitignore` or [keep it in the checkout](configuration.md#project-settings) with `retain`.

`Restored cache` lists the paths Warm copied into the checkout. To see whether the compiler used them, check the build log or the hit and miss counts under `Compiler cache`. These counts appear when the profile specifies which messages to count. For TypeScript, [check the compiler settings](build-tools.md#compiler-settings) if inspection failed or timed out.

### Find the log and timings

Run `warm history` to find the log for one of the last ten builds in the pool. Warm rewrites source paths in diagnostics so you can open the files in your worktree.

For binary output, use `warm run --raw` to pass the output through unchanged and skip the log. If the command opens `/dev/tty` for a password or an interactive prompt, use [`warm run --in-place`](../GUIDE.md#run-in-your-own-worktree).

To see where the time went, run `warm explain --json`. The report gives separate times for the queue, checkout synchronisation, the build and output delivery. The synchronisation time (`syncMs`) includes the time Warm spent on cache restoration (`restoreMs`). You can find the restored paths under `reuse.restoredCaches` and any conflicts under `reuse.skippedCaches`.

### Locate a checkout

Run `warm pool list` from any worktree to see the paths to your build checkouts. For a main checkout at `~/Projects/App`, Warm keeps them under `~/Projects/.warm/App-<hash>/` and names them `build-1`, `build-2` and so on. If you've moved the repository, `warm doctor` can identify checkouts left at the old location.

## A build was interrupted

Your existing products stay in place if you cancel before Warm starts to copy the new ones back. If you interrupt the copy, run `warm status` to roll back the unfinished delivery. Warm keeps the products from any completed delivery.

If you switch commits partway through a `--write-back`, Warm may ask you to return to the original commit and run `warm status` to recover the source edits.

## File cloning fails

Check that your worktree and the build checkout are on the same volume and that the filesystem supports file cloning. APFS on macOS and reflink-enabled XFS on Linux both support it.

Warm checks that it can clone a file before it runs the command, even if the worktree has no files to copy. It also reports errors if a clone fails during a cache save or restore.

On a filesystem without clone support, you can run commands with `warm run --in-place` and inspect your checkouts.

## Output timestamps and permissions

Warm can leave an output directory in place if its contents and metadata match those in the build checkout. It checks modification times but ignores differences in access times because a read can change a file's access time.

On Linux, regular files and directories keep their permissions, timestamps, POSIX access control lists and user extended attributes. Cloned files belong to the user who ran Warm and receive the destination's security label. Warm clears the setuid and setgid bits.

## Worktree creation fails

Check the [Git requirements for `warm worktree add`](../GUIDE.md#choose-a-path-for-a-new-worktree). Warm checks the version of Git on your `PATH` and the settings in both worktrees, but assumes your Git builds and filesystem support nanosecond timestamps. If you build Git yourself, leave `NO_NSEC` unset.

If Warm fails after Git registers the worktree, the worktree and branch remain in place. Run `warm worktree list` and inspect the checkout before you use it.

If `warm acquire feature/search` creates the checkout but can't clone the cache, the error message includes the checkout path. You can repeat the command to get the path without another attempt to copy the cache.

## Git checks out the whole worktree

Git handles the whole checkout if the repository has no commits, uses sparse checkout or has replacement objects. This also applies if you store hooks inside the new worktree or use a `post-checkout` or `post-index-change` hook.

## A hook uses the wrong Git index

An in-place command in your current directory inherits Git settings such as `GIT_INDEX_FILE`, which a hook can set to select its own index. When Warm runs the command in another directory or in a build checkout, it clears inherited repository-local Git settings first.
