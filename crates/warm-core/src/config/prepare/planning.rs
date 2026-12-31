use super::{Plan, Step, pattern::Pattern};
use anyhow::Result;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

/// Whether to skip a generator, verify its existing output or prepare it for this command.
pub(super) enum Action {
    Skip,
    Verify(PathBuf),
    Prepare,
}

/// A preparation step with its input dependencies and any shared output it must restore or clear.
pub(super) struct Planned<'a> {
    pub(super) step: &'a Step,
    pub(super) action: Action,
    pub(super) dependencies: BTreeMap<PathBuf, Vec<usize>>,
    pub(super) clear: Vec<PathBuf>,
    pub(super) restore: Option<PathBuf>,
    pub(super) patterns: Vec<Pattern>,
}

type Writers = BTreeMap<PathBuf, Vec<usize>>;

/// Plans the steps for this command and returns the shared-output writers to record after success.
///
/// # Errors
///
/// Returns an error if an input pattern or its relationship to an earlier output cannot be
/// resolved.
pub(super) fn schedule<'a>(
    plan: &'a Plan<'_>,
    checkout: &Path,
    prior: Writers,
) -> Result<(Vec<Planned<'a>>, Writers)> {
    let mut steps = Vec::new();
    let mut owners: BTreeMap<PathBuf, Vec<usize>> = BTreeMap::new();

    for (index, selection) in plan.steps.iter().enumerate() {
        let step = selection.definition;
        let patterns = step
            .inputs
            .iter()
            .map(|p| Pattern::new(p))
            .collect::<Result<Vec<_>>>()?;

        let mut deps = BTreeMap::new();
        for (out, writers) in &owners {
            for pat in &patterns {
                if pat.reads(checkout, out)? {
                    deps.insert(out.clone(), writers.clone());
                    break;
                }
            }
        }

        steps.push(Planned {
            step,
            action: if selection.matches_command {
                Action::Prepare
            } else {
                Action::Skip
            },
            patterns,
            dependencies: deps,
            clear: Vec::new(),
            restore: None,
        });
        for output in &step.outputs {
            owners.entry(output.clone()).or_default().push(index);
        }
    }

    verify_skipped_generators(&mut steps, &prior);
    let writers = schedule_shared_outputs(&mut steps, owners, prior);
    Ok((steps, writers))
}

fn schedule_shared_outputs(
    steps: &mut [Planned<'_>],
    owners: Writers,
    mut prior: Writers,
) -> Writers {
    let mut next = BTreeMap::new();

    for (output, writers) in owners.into_iter().filter(|(_, w)| w.len() > 1) {
        let selected: Vec<_> = writers
            .iter()
            .copied()
            .filter(|i| matches!(steps[*i].action, Action::Prepare))
            .collect();

        let previous = prior.remove(&output).unwrap_or_default();
        if let Some(first) = selected.first()
            && !selected.starts_with(&previous)
        {
            steps[*first].clear.push(output.clone());
        }

        if let Some(last) = previous.last() {
            for i in 0..steps.len().min(last.saturating_add(1)) {
                let (producers, consumers) = steps.split_at_mut(i);
                let consumer = &consumers[0];
                if matches!(consumer.action, Action::Skip) {
                    continue;
                }
                if let Some(writers) = consumer.dependencies.get(&output) {
                    for &writer in writers {
                        let producer = &mut producers[writer];
                        if !matches!(producer.action, Action::Skip) {
                            producer.restore = Some(output.clone());
                        }
                    }
                }
            }
        }

        for w in &selected {
            if !previous.contains(w) {
                steps[*w].restore = Some(output.clone());
            }
        }

        next.insert(
            output,
            if selected.is_empty() {
                previous
            } else {
                selected
            },
        );
    }

    next
}

/// Marks skipped producers whose outputs a later step needs to verify before it can run.
fn verify_skipped_generators(steps: &mut [Planned<'_>], prior: &Writers) {
    for index in (0..steps.len()).rev() {
        let (producers, consumers) = steps.split_at_mut(index);
        let consumer = &consumers[0];
        if matches!(consumer.action, Action::Skip) {
            continue;
        }

        for (output, writers) in &consumer.dependencies {
            if writers
                .iter()
                .any(|&writer| matches!(producers[writer].action, Action::Prepare))
            {
                continue;
            }

            let previous = prior.get(output);
            let wrote_previous = |writer: &usize| previous.is_some_and(|ids| ids.contains(writer));
            let has_previous_writer = writers.iter().any(wrote_previous);
            for &writer in writers {
                if !has_previous_writer || wrote_previous(&writer) {
                    producers[writer].action = Action::Verify(output.clone());
                }
            }
        }
    }
}
