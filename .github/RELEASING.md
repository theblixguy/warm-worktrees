# Releasing Warm

1. Set the version under `[workspace.package]` in `Cargo.toml`. Use that exact version for the local crates under `[workspace.dependencies]` and update `Cargo.lock`. Run `python3 .github/check-release.py` to check the versions. Make sure those changes are on `main`, then check out the commit you want to release. Run `git log -1 --oneline` to confirm which commit you have checked out.

2. Create a local Git tag for that commit. A tag gives the commit a name. Warm uses the version from `Cargo.toml` with a lowercase `v` at the start. For version `0.1.1`, use this command.

   ```sh
   git tag v0.1.1
   ```

   For a prerelease such as `0.2.0-rc.1`, use `v0.2.0-rc.1` as the tag name in both commands.

3. Check that each crate has trusted publishing configured for this repository and `release.yml`. When you're ready to publish, push the tag to GitHub. This starts the release workflow.

   ```sh
   git push origin v0.1.1
   ```

4. Check the [release run in GitHub Actions](https://github.com/theblixguy/warm-worktrees/actions/workflows/release.yml). It tests Warm on macOS and Linux, uploads the binary archives and SHA-256 checksums to GitHub Releases, then publishes `warm-core`, `warm-typescript` and `warm-worktrees` to crates.io in dependency order. For the latest stable release, it also updates the Homebrew formula. If that update fails, fix the error and rerun the failed job.

## Add a TypeScript release

Check that the npm release uses a compiler layout Warm recognises. If the launcher loads a new file, update the checks in `crates/warm-typescript/src/compiler.rs` and the checksum script before adding the release.

To update `crates/warm-typescript/src/releases.json`, pass the official TypeScript archive to the script. For a native release, include the matching platform archives for macOS and Linux in the same command.

```sh
node .github/typescript-checksums.mjs typescript-7.0.2.tgz typescript-darwin-*.tgz typescript-linux-*.tgz
```
