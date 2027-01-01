use crate::config::Remarks;
use regex::Regex;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::{Component, Path},
};

struct LoggedReader<R, W> {
    input: R,
    log: W,
}

impl<R: Read, W: Write> Read for LoggedReader<R, W> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let read = self.input.read(buffer)?;
        self.log.write_all(&buffer[..read])?;
        Ok(read)
    }
}

/// Logs the original bytes and writes diagnostics with checkout paths mapped back to the source.
///
/// Returns the counts of lines matching the configured hit and miss remarks, in that order.
///
/// # Errors
///
/// Returns an I/O error if reading, logging or forwarding the stream fails.
pub(super) fn forward(
    input: impl Read,
    mut dest: impl Write,
    log: impl Write,
    checkout: &Path,
    source: &Path,
    remarks: Option<&Remarks>,
) -> io::Result<(usize, usize)> {
    let mut input = BufReader::new(LoggedReader { input, log });
    let mut line = Vec::new();
    let mut hits = 0;
    let mut misses = 0;

    loop {
        line.clear();
        if input.read_until(b'\n', &mut line)? == 0 {
            break;
        }

        let text = String::from_utf8_lossy(&line);
        if let Some(remarks) = remarks {
            let line = text.trim_end_matches(['\r', '\n']);
            if line == remarks.hit {
                hits += 1;
            } else if line == remarks.miss {
                misses += 1;
            }
        }

        dest.write_all(rewrite(&text, checkout, source).as_bytes())
            .map_err(|e| {
                if e.raw_os_error() == Some(libc::EBADF) {
                    io::Error::new(e.kind(), format!("EBADF: {e}"))
                } else {
                    e
                }
            })?;
        dest.flush()?;
    }

    Ok((hits, misses))
}

fn rewrite(text: &str, checkout: &Path, source: &Path) -> String {
    let full = checkout.to_string_lossy();
    let mut result = text.to_owned();

    for root in std::iter::once(full.as_ref()).chain(
        full.strip_prefix("/private")
            .filter(|p| p.starts_with("/tmp/") || p.starts_with("/var/")),
    ) {
        if !result.contains(root) {
            continue;
        }

        let mut replaced = String::new();
        let mut last = 0;

        for (start, _) in result.match_indices(root) {
            let before = result[..start].chars().next_back();
            if before.is_some_and(|c| !c.is_whitespace() && !"\"'(`=:[,".contains(c)) {
                continue;
            }

            let end = start + root.len();
            let tail = &result[end..];
            let matched = tail.strip_prefix('/').map_or_else(
                || {
                    tail.chars()
                        .next()
                        .is_none_or(|c| c.is_whitespace() || "\"')`],:;".contains(c))
                },
                |suffix| source_path(suffix, checkout, source),
            );

            if matched {
                replaced.push_str(&result[last..start]);
                replaced.push_str(&source.to_string_lossy());
                last = end;
            }
        }

        replaced.push_str(&result[last..]);
        result = replaced;
    }

    result
}

fn source_path(text: &str, checkout: &Path, source: &Path) -> bool {
    static SUFFIX: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| {
        Regex::new(r#"(?m)[\r\n\t]|["'](?:[\s,:;)\]]|$)|:(?:\d|\s|$)|\(\d+,\d+\):|\s(?:/|-[\w-])"#)
            .expect("constant diagnostic suffix")
    });

    let name = &text[..SUFFIX.find(text).map_or(text.len(), |m| m.start())];
    if Path::new(name)
        .components()
        .any(|component| component == Component::ParentDir)
    {
        return false;
    }

    for end in std::iter::once(name.len()).chain(
        name.char_indices()
            .rev()
            .filter(|(_, c)| c.is_whitespace() || ",;()]".contains(*c))
            .map(|(i, _)| i),
    ) {
        if end == 0 && !name.is_empty() {
            continue;
        }

        if source.join(&name[..end]).exists() {
            return true;
        }

        if checkout.join(&name[..end]).exists() {
            return false;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_log_write_error_is_reported_before_displaying_partial_output() {
        let log = std::fs::File::open("/dev/null").expect("open a read-only log");
        let mut screen = Vec::new();
        let path = Path::new("/workspace");
        let error = forward(&b"building"[..], &mut screen, log, path, path, None)
            .expect_err("cannot append to a read-only log");
        assert_eq!(error.raw_os_error(), Some(libc::EBADF));
        assert!(
            screen.is_empty(),
            "the failed log write should interrupt forwarding"
        );
    }
}
