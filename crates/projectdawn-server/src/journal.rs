//! The journal: one event, one line.

use std::io::{self, Write};

/// A place to write the journal to, every event on one line of its own.
///
/// A refusal may write down what a client sent, a spell's name or the place of
/// a slot. The logging library escapes what would move a terminal's cursor, but
/// not a line break, and what came after one read as an event of the server's
/// own: a modified client could put anything there, a GM who logged in or a
/// save that failed (found 2026-12-31).
pub struct OneLineEach<W>(pub W);

impl<W: Write> Write for OneLineEach<W> {
    /// One event, as the logging library hands it over: whole, its own line
    /// break last.
    fn write(&mut self, event: &[u8]) -> io::Result<usize> {
        let text = event.strip_suffix(b"\n").unwrap_or(event);
        if text.iter().any(|b| matches!(b, b'\n' | b'\r')) {
            let mut line = Vec::with_capacity(event.len() + 16);
            for b in text {
                match b {
                    b'\n' => line.extend_from_slice(b"\\n"),
                    b'\r' => line.extend_from_slice(b"\\r"),
                    _ => line.push(*b),
                }
            }
            line.extend_from_slice(&event[text.len()..]);
            self.0.write_all(&line)?;
        } else {
            self.0.write_all(event)?;
        }
        Ok(event.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A page that can be read when the logging library is done with it.
    #[derive(Clone, Default)]
    struct Page(Arc<Mutex<Vec<u8>>>);

    impl Write for Page {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn what_a_client_wrote_begins_no_line_of_its_own() {
        let page = Page::default();
        let to = page.clone();
        let journal = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || OneLineEach(to.clone()))
            .finish();
        let sent = "Smite\r\n2027-01-01T00:00:00Z  INFO projectdawn_server: GM account connected";
        tracing::subscriber::with_default(journal, || {
            tracing::info!(spell = %sent, "unknown spell");
            tracing::info!("the next event");
        });
        let text = String::from_utf8(page.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = text.split('\n').collect();
        let [first, second, ""] = &lines[..] else {
            panic!("two events, two lines: {text}");
        };
        assert!(first.contains("unknown spell") && first.contains(r"Smite\r\n2027"));
        assert!(second.ends_with("the next event"));
    }
}
