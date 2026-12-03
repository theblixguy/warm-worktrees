use rustix::{
    event::{PollFd, PollFlags, poll},
    io::ioctl_fionread,
};
use std::{
    io::{self, PipeReader, Read, Take},
    os::fd::AsFd,
};

/// Reads a command's buffered diagnostics even when a detached process keeps the pipe open.
pub(super) struct DiagnosticPipe<R> {
    input: Take<R>,
    finished: Option<PipeReader>,
}

impl<R: Read> DiagnosticPipe<R> {
    /// Watches for the supervisor to close the write end after the command exits.
    pub(super) fn new(input: R, finished: PipeReader) -> Self {
        Self {
            input: input.take(u64::MAX),
            finished: Some(finished),
        }
    }
}

impl<R: AsFd + Read> Read for DiagnosticPipe<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        if let Some(finished) = &self.finished {
            let mut events = [
                PollFd::new(self.input.get_ref(), PollFlags::IN),
                PollFd::new(finished, PollFlags::IN),
            ];
            poll(&mut events, None)?;
            if !events[1].revents().is_empty() {
                let buffered = ioctl_fionread(self.input.get_ref())?;
                self.input.set_limit(buffered);
                self.finished = None;
            }
        }
        self.input.read(buffer)
    }
}
