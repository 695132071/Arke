//! What Arke's helper processes and Arke share to talk (the menu host `shell_host.rs`, the
//! thumbnail host `thumb_host.rs`, the phone host `phone_host.rs`): one JSON message per line
//! over the host's stdin and stdout.
//!
//! - [`host_command`] starts this exe as a host, or in tests the test binary running the one test
//!   that stands in for the host.
//! - [`parse_reply`] finds a reply on a line of the host's output, whatever else is on it (an
//!   extension's own output, the test harness's); [`read_replies`] reads them on a thread.
//! - [`start_writer`] owns a host's output, so replies can come from any of its threads.
//! - [`notes`] sends a host's log lines to Arke, which writes them to its own log.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};

use serde::de::DeserializeOwned;

/// The test that stands in for a host in tests: the test binary is started running only it,
/// with the environment variable `env` set so it knows it is the host.
pub(crate) struct StandIn {
    /// Its full name, `module::tests::host_child`.
    pub(crate) test: &'static str,
    pub(crate) env: &'static str,
}

/// The command that starts a host: this exe with `args`; in tests the test binary running only
/// `stand_in`. Its stdin and stdout are piped, its stderr dropped.
pub(crate) fn host_command(args: &[&str], stand_in: &StandIn) -> std::io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    if cfg!(test) {
        command
            .args([
                stand_in.test,
                "--exact",
                "--ignored",
                "--nocapture",
                "--test-threads",
                "1",
            ])
            .env(stand_in.env, "1");
    } else {
        command.args(args);
    }
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    Ok(command)
}

/// The reply on a line of a host's output: every reply is an object whose first field is its
/// `id`. What was printed without ending its line comes before it; a line with only such output
/// has none.
pub(crate) fn parse_reply<T: DeserializeOwned>(line: &[u8]) -> Option<T> {
    const START: &[u8] = b"{\"id\":";
    let at = line.windows(START.len()).position(|w| w == START)?;
    serde_json::from_slice(&line[at..]).ok()
}

/// Reads the replies on `output` on a thread named `name`, in order; the channel ends when the
/// output does (the host ended). Bytes, not text: one line that isn't UTF-8 (an extension's own
/// output, in the system's code page) would end the reading (#949).
pub(crate) fn read_replies<T, R>(output: R, name: &str) -> std::io::Result<flume::Receiver<T>>
where
    T: DeserializeOwned + Send + 'static,
    R: Read + Send + 'static,
{
    let (tx, rx) = flume::unbounded::<T>();
    on_replies(output, name, move |reply| tx.send(reply).is_ok(), || {})?;
    Ok(rx)
}

/// As [`read_replies`], handing each reply to `each` until it returns false; `ended` is called
/// once the output ends (the host ended) or `each` stopped.
pub(crate) fn on_replies<T, R>(
    output: R,
    name: &str,
    mut each: impl FnMut(T) -> bool + Send + 'static,
    ended: impl FnOnce() + Send + 'static,
) -> std::io::Result<()>
where
    T: DeserializeOwned + Send + 'static,
    R: Read + Send + 'static,
{
    std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            for line in BufReader::new(output).split(b'\n') {
                let Ok(line) = line else { break };
                if let Some(reply) = parse_reply(&line)
                    && !each(reply)
                {
                    break;
                }
            }
            ended();
        })?;
    Ok(())
}

/// What the thread that owns a host's output is sent.
pub(crate) enum Out {
    /// A line to write, with its line break.
    Line(String),
    /// Answered once everything sent before is written.
    Written(flume::Sender<()>),
    /// Ends the thread once everything sent before is written.
    End,
}

/// The thread, named `name`, that owns a host's output: replies come from the request loop and
/// from other threads of the host.
pub(crate) fn start_writer<W: Write + Send + 'static>(
    output: W,
    name: &str,
) -> (flume::Sender<Out>, Option<std::thread::JoinHandle<()>>) {
    let (out_tx, out_rx) = flume::unbounded::<Out>();
    let writer = std::thread::Builder::new()
        .name(name.to_owned())
        .spawn(move || {
            let mut output = output;
            for out in out_rx {
                match out {
                    Out::Line(line) => {
                        let _ = output
                            .write_all(line.as_bytes())
                            .and_then(|()| output.flush());
                    }
                    Out::Written(done) => {
                        let _ = done.send(());
                    }
                    Out::End => break,
                }
            }
        })
        .ok();
    (out_tx, writer)
}

/// Waits until everything sent so far is written, so Arke gets it even if this process ends now.
pub(crate) fn wait_written(out_tx: &flume::Sender<Out>) {
    let (done, written) = flume::bounded(1);
    if out_tx.send(Out::Written(done)).is_ok() {
        // An error means the writer is gone, and Arke with it.
        let _ = written.recv();
    }
}

/// A host's log. A host has no file of its own, so while it serves Arke its lines go to Arke
/// ([`send_with`]), and Arke writes them to its log: what a menu command did, or what a phone's
/// driver answered, shows there (#1877). Lines from before or after are dropped.
pub(crate) mod notes {
    use parking_lot::Mutex;

    type Sink = Box<dyn Fn(String) + Send>;

    /// Where lines go while requests are served.
    static SINK: Mutex<Option<Sink>> = Mutex::new(None);

    struct Forward;

    static FORWARD: Forward = Forward;

    impl log::Log for Forward {
        fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
            metadata.level() <= log::Level::Info
        }

        fn log(&self, record: &log::Record<'_>) {
            let Some(line) = line(record) else {
                return;
            };
            if let Some(send) = SINK.lock().as_ref() {
                send(line);
            }
        }

        fn flush(&self) {}
    }

    /// The text Arke is sent for `record`: info and above, with where it comes from.
    pub(crate) fn line(record: &log::Record<'_>) -> Option<String> {
        (record.level() <= log::Level::Info)
            .then(|| format!("{} {}: {}", record.level(), record.target(), record.args()))
    }

    /// Makes this process's log the host's: once, as the host starts.
    pub(crate) fn install() {
        if log::set_logger(&FORWARD).is_ok() {
            log::set_max_level(log::LevelFilter::Info);
        }
    }

    /// Lines go out with `send` from now on.
    pub(crate) fn send_with(send: impl Fn(String) + Send + 'static) {
        *SINK.lock() = Some(Box::new(send));
    }

    /// Lines are dropped from now on.
    pub(crate) fn stop() {
        SINK.lock().take();
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Info and above go to Arke with their level and source; debug lines stay out.
        #[test]
        fn info_lines_become_notes() {
            let sent = line(
                &log::Record::builder()
                    .args(format_args!("send to Desktop: taken"))
                    .level(log::Level::Info)
                    .target("menu")
                    .build(),
            );
            assert_eq!(sent.as_deref(), Some("INFO menu: send to Desktop: taken"));
            let debug = line(
                &log::Record::builder()
                    .args(format_args!("detail"))
                    .level(log::Level::Debug)
                    .build(),
            );
            assert!(debug.is_none());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Deserialize)]
    struct Said {
        id: u64,
    }

    /// A reply is found after what else was printed on its line; a line without one has none.
    #[test]
    fn a_reply_is_found_after_other_output() {
        let reply = |line: &[u8]| parse_reply::<Said>(line).map(|r| r.id);
        assert_eq!(reply(b"{\"id\":7}"), Some(7));
        assert_eq!(reply(b"test host_child ... {\"id\":7}"), Some(7));
        assert_eq!(reply(b"\xff\xfe extension output {\"id\":8}"), Some(8));
        assert_eq!(reply(b"test host_child ... "), None);
        assert_eq!(reply(b""), None);
    }
}
