//! Build real Git worktrees and check the files published back to each caller.

mod git_worktrees;
mod inputs;
mod inventory;
mod products;
mod project;
mod recovery;
mod staging;
#[cfg(target_os = "macos")]
mod symbols;
mod writeback;

#[path = "../support/polling.rs"]
mod polling;

#[path = "../support/git_environment.rs"]
mod git_environment;
