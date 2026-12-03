use super::{Format, program};
use anyhow::Result;
use clap::{Arg, Command};
use serde::Serialize;

#[derive(Serialize)]
struct Entry {
    usage: String,
    description: String,
}

/// Prints the available Warm commands with their usage and descriptions.
///
/// # Errors
///
/// Returns an error if the catalogue cannot be encoded as JSON.
pub(crate) fn catalogue(format: Format) -> Result<()> {
    let mut rows = Vec::new();
    list_commands(&program(), "", &mut rows);
    rows.push(Entry {
        usage: "--version".into(),
        description: "Print the installed version.".into(),
    });
    if format == Format::Json {
        println!("{}", serde_json::to_string(&rows)?);
    } else {
        for e in rows {
            println!("warm {}  {}", e.usage, e.description);
        }
    }

    Ok(())
}

fn list_commands(parent: &Command, prefix: &str, entries: &mut Vec<Entry>) {
    for command in parent.get_subcommands() {
        let name = format!("{prefix}{}", command.get_name());
        entries.push(Entry {
            usage: command_usage(command, &name),
            description: command.get_about().map_or_default(ToString::to_string),
        });
        list_commands(command, &format!("{name} "), entries);
    }
}

fn command_usage(command: &Command, name: &str) -> String {
    if let Some(usage) = command.get_overridden_usage() {
        return usage.to_string().trim_start_matches("warm ").to_owned();
    }

    let mut parts = vec![name.to_owned()];
    parts.extend(command.get_arguments().map(argument_usage));
    if command.has_subcommands() {
        parts.push(
            if command.is_subcommand_required_set() {
                "<command>"
            } else {
                "[command]"
            }
            .to_owned(),
        );
    }

    parts.join(" ")
}

fn argument_usage(arg: &Arg) -> String {
    if let Some(long) = arg.get_long() {
        let mut flag = arg.get_short().map_or_else(
            || format!("--{long}"),
            |short| format!("-{short}, --{long}"),
        );
        for name in arg
            .get_value_names()
            .filter(|_| arg.get_action().takes_values())
            .unwrap_or_default()
        {
            flag.push_str(" <");
            flag.push_str(name.as_str());
            flag.push('>');
        }

        return if arg.is_required_set() {
            flag
        } else {
            format!("[{flag}]")
        };
    }

    if arg.is_last_set() {
        return "-- <command> [args...]".into();
    }

    let name = arg
        .get_value_names()
        .and_then(|names| names.first())
        .map_or_else(|| arg.get_id().to_string(), ToString::to_string);

    if arg.is_required_set() {
        format!("<{name}>")
    } else {
        format!("[{name}]")
    }
}
