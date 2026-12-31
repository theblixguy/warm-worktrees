use super::paths;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// The configured subcommands and flags that select a profile for an invocation.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Condition {
    subcommands: Option<Vec<String>>,
    skip_first_prefix: Option<String>,
    flags: Option<Vec<String>>,
}

/// One option name or a set of aliases for the same project location.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(untagged)]
pub(super) enum LocationOption {
    Name(String),
    Aliases(Vec<String>),
}

/// Borrowed command conditions shared by profiles and preparation steps.
pub(super) struct ArgumentFilter<'a> {
    pub(super) subcommands: Option<&'a [String]>,
    pub(super) flags: Option<&'a [String]>,
    pub(super) skip_first_prefix: Option<&'a str>,
}

impl Condition {
    /// Borrows the configured conditions for matching or validation.
    pub(super) fn filter(&self) -> ArgumentFilter<'_> {
        ArgumentFilter {
            subcommands: self.subcommands.as_deref(),
            flags: self.flags.as_deref(),
            skip_first_prefix: self.skip_first_prefix.as_deref(),
        }
    }
}

impl ArgumentFilter<'_> {
    /// Checks that the subcommands, flag names and optional leading prefix form a valid filter.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid condition or a prefix without a subcommand list.
    pub(super) fn validate(&self) -> Result<()> {
        if let Some(items) = self.subcommands {
            ensure!(
                !items.is_empty() && items.iter().all(|s| word(s)),
                "Expected subcommands"
            );
        }

        if let Some(items) = self.flags {
            ensure!(
                !items.is_empty() && items.iter().all(|s| flag(s)),
                "Expected option names"
            );
        }

        if let Some(prefix) = self.skip_first_prefix {
            ensure!(
                word(prefix) && self.subcommands.is_some(),
                "skipFirstPrefix requires subcommands"
            );
        }

        Ok(())
    }

    /// Checks the selected subcommand and requires every configured flag before the first `--`.
    pub(super) fn matches(&self, command: &[String]) -> bool {
        let args = arguments(command);
        let first = args.first();
        let verb = if self
            .skip_first_prefix
            .zip(first)
            .is_some_and(|(p, a)| a.starts_with(p))
        {
            args.get(1)
        } else {
            first
        };
        self.subcommands
            .is_none_or(|subs| verb.is_some_and(|s| subs.contains(s)))
            && self
                .flags
                .is_none_or(|flags| flags.iter().all(|f| args.contains(f)))
    }
}

impl LocationOption {
    /// Checks that the location has at least one name and that each name is a valid flag.
    pub(super) fn is_valid(&self) -> bool {
        match self {
            Self::Name(name) => flag(name),
            Self::Aliases(names) => !names.is_empty() && names.iter().all(|name| flag(name)),
        }
    }

    /// Returns the value of the last matching option. A final option without a value yields an
    /// empty string.
    pub(super) fn value_in<'a>(&self, args: &'a [String]) -> Option<&'a str> {
        let names: &[String] = match self {
            Self::Name(name) => std::slice::from_ref(name),
            Self::Aliases(names) => names,
        };
        args.iter().enumerate().rev().find_map(|(i, arg)| {
            names
                .iter()
                .find_map(|name| named_value(arg, args.get(i + 1), name))
                .or_else(|| {
                    names.iter()
                        .filter(|name| matches!(name.as_bytes(), [b'-', letter] if letter.is_ascii_alphabetic()))
                        .find_map(|short| arg.strip_prefix(short))
                })
        })
    }
}

/// Accepts a nonempty argument with no NUL or line break.
pub(super) fn word(s: &str) -> bool {
    !s.is_empty() && !s.contains(['\0', '\r', '\n'])
}

/// Accepts one filename component and excludes the special names `.` and `..`.
pub(super) fn filename(s: &str) -> bool {
    word(s) && !s.contains('/') && !matches!(s, "." | "..")
}

/// Accepts an option name beginning with one or two hyphens and containing no value or whitespace.
pub(super) fn flag(s: &str) -> bool {
    let Some(name) = s.strip_prefix("--").or_else(|| s.strip_prefix('-')) else {
        return false;
    };

    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains(['=', '\0'])
        && !name.contains(char::is_whitespace)
}

/// Checks whether a name can identify a shell environment variable.
pub(super) fn variable(s: &str) -> bool {
    s.as_bytes()
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// Accepts a bare executable name or a repository-relative script beginning with `./`.
///
/// # Errors
///
/// Returns an error for an invalid name or a script path outside the permitted repository paths.
pub(super) fn validate_executable(s: &str) -> Result<()> {
    if let Some(script) = s.strip_prefix("./") {
        ensure!(
            word(s) && !s.ends_with('/'),
            "Expected a project-relative executable file"
        );
        paths::normalize(Path::new(script))?;
    } else {
        ensure!(filename(s), "Expected an executable name");
    }

    Ok(())
}

/// Returns the names a profile can match, with a project-relative spelling first when available.
pub(super) fn executable_names(
    profiles: &super::Profiles,
    source: &Path,
    cwd: &Path,
    executable: &str,
) -> Vec<String> {
    let mut result = Vec::new();
    let path = Path::new(executable);

    if executable.contains('/') {
        let absolute = paths::joined(cwd, path);
        if let Ok(rel) = absolute.strip_prefix(source) {
            result.push(format!("./{}", rel.display()));
        }

        if !path.is_absolute()
            && !profiles
                .compilers
                .iter()
                .filter_map(|c| c.launcher)
                .any(|launcher| absolute.ends_with(launcher))
        {
            return result;
        }
    }

    if let Some(name) = path.file_name() {
        result.push(name.to_string_lossy().into_owned());
    }

    result
}

/// Borrows the build tool's arguments up to its first `--` separator.
///
/// # Panics
///
/// Panics if the command is empty.
pub(super) fn arguments(cmd: &[String]) -> &[String] {
    let args = &cmd[1..];
    args.split_once(|arg| arg == "--")
        .map_or(args, |(options, _)| options)
}

/// Reads the last occurrence of an option in separate or `name=value` form.
pub(super) fn option_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    args.iter()
        .enumerate()
        .rev()
        .find_map(|(i, arg)| named_value(arg, args.get(i + 1), flag))
}

fn named_value<'a>(arg: &'a str, next: Option<&'a String>, flag: &str) -> Option<&'a str> {
    if arg == flag {
        Some(next.map_or_default(String::as_str))
    } else {
        arg.strip_prefix(flag)?.strip_prefix('=')
    }
}
