use super::group;
use anyhow::Result;
use rustix::process::Signal;
use signal_hook::{
    SigId,
    consts::{SIGHUP, SIGINT, SIGTERM},
    flag,
    iterator::{Handle, Signals},
};
use std::{
    fs, io,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

const TERMINATION_SIGNALS: [i32; 3] = [SIGINT, SIGTERM, SIGHUP];

/// Keeps a managed build cancellable from the queue through output delivery.
pub(crate) struct ManagedSignals {
    between_commands: Arc<AtomicBool>,
    exit_code: Arc<AtomicUsize>,
    registrations: Vec<SigId>,
}

/// Forwards signals for the lifetime of a child and stops the forwarding thread on drop.
pub(super) struct ForwardSignals {
    handle: Handle,
    thread: Option<thread::JoinHandle<()>>,
}

impl ManagedSignals {
    /// Installs termination handlers before the build takes a lease.
    ///
    /// # Errors
    ///
    /// Returns an I/O error if the operating system cannot register a handler.
    pub(crate) fn install() -> io::Result<Self> {
        let mut signals = Self {
            between_commands: Arc::new(AtomicBool::new(true)),
            exit_code: Arc::default(),
            registrations: Vec::new(),
        };
        for signal in TERMINATION_SIGNALS {
            let code = 128 + signal;
            signals.registrations.push(flag::register_usize(
                signal,
                Arc::clone(&signals.exit_code),
                usize::try_from(code).map_err(io::Error::other)?,
            )?);
            signals
                .registrations
                .push(flag::register_conditional_shutdown(
                    signal,
                    code,
                    Arc::clone(&signals.between_commands),
                )?);
        }
        Ok(signals)
    }

    /// Lets the supervisor forward termination signals while it starts and waits for a child.
    pub(super) fn supervise<T>(&self, run: impl FnOnce(Signals) -> Result<T>) -> Result<T> {
        let signals = Signals::new(TERMINATION_SIGNALS)?;
        self.between_commands.store(false, Ordering::SeqCst);
        let result = run(signals);
        self.between_commands.store(true, Ordering::SeqCst);
        result
    }

    /// Uses the child’s exit status unless it handled a termination signal and reported success.
    pub(super) fn exit_code(&self, status: std::process::ExitStatus) -> i32 {
        if status.success() {
            i32::try_from(self.exit_code.load(Ordering::SeqCst))
                .expect("registered shell exit code")
        } else {
            super::exit_code(status)
        }
    }
}

impl Drop for ManagedSignals {
    fn drop(&mut self) {
        for registration in self.registrations.drain(..) {
            signal_hook::low_level::unregister(registration);
        }
    }
}

impl ForwardSignals {
    /// Forwards the registered signals to the foreground group named in the file, or to the
    /// supplied process group when no file is given.
    pub(super) fn start(mut signals: Signals, pid: u32, foreground: Option<PathBuf>) -> Self {
        let handle = signals.handle();
        let worker = thread::spawn(move || {
            for signal in signals.forever() {
                let group = if let Some(file) = &foreground {
                    let mut group = None;
                    for _ in 0..100 {
                        group = fs::read_to_string(file)
                            .ok()
                            .and_then(|v| v.trim().parse().ok());
                        if group.is_some() {
                            break;
                        }

                        thread::sleep(Duration::from_millis(5));
                    }

                    group
                } else {
                    Some(pid)
                };
                if let Some(id) = group
                    && let Some(signal) = Signal::from_named_raw(signal)
                {
                    let _ = group::send_signal(id, signal);
                }
            }
        });
        Self {
            handle,
            thread: Some(worker),
        }
    }
}

impl Drop for ForwardSignals {
    fn drop(&mut self) {
        self.handle.close();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
