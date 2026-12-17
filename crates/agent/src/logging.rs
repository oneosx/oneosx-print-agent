//! Logging of the desktop shell and the headless server: stderr, a
//! daily-rotated file in the data directory, and an in-memory tail the Logs
//! page shows live.
//!
//! Log records never contain print content or tokens (see AGENTS.md); this
//! module only routes what the rest of the code emits.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use tokio::sync::broadcast;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{Builder as RollingBuilder, Rotation};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

const TAIL_CAPACITY: usize = 500;
const KEPT_LOG_FILES: usize = 7;

/// Mirrored by `LogLine` in `ui/src/api.ts`.
#[derive(Debug, Clone, Serialize)]
pub struct LogLine {
    pub time: String,
    pub level: &'static str,
    pub target: String,
    pub message: String,
}

/// Recent log lines plus a live feed of new ones. [`init`] creates the one
/// the global subscriber feeds; [`LogTail::default`] makes a detached one
/// (tests).
#[derive(Clone)]
pub struct LogTail {
    lines: Arc<Mutex<VecDeque<LogLine>>>,
    live: broadcast::Sender<LogLine>,
}

impl Default for LogTail {
    fn default() -> Self {
        Self {
            lines: Arc::new(Mutex::new(VecDeque::with_capacity(TAIL_CAPACITY))),
            live: broadcast::channel(TAIL_CAPACITY).0,
        }
    }
}

impl LogTail {
    /// Oldest first.
    pub fn snapshot(&self) -> Vec<LogLine> {
        let lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
        lines.iter().cloned().collect()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<LogLine> {
        self.live.subscribe()
    }

    fn push(&self, line: LogLine) {
        {
            let mut lines = self.lines.lock().unwrap_or_else(PoisonError::into_inner);
            if lines.len() == TAIL_CAPACITY {
                lines.pop_front();
            }
            lines.push_back(line.clone());
        }
        // No receivers simply means the window is not listening yet.
        let _ = self.live.send(line);
    }
}

/// Keeps the file writer flushing; hold it until the process exits.
pub struct LogGuard {
    _file: Option<WorkerGuard>,
}

/// Installs the global subscriber. `RUST_LOG` overrides the default `info`
/// filter. A log directory that cannot be created only disables file
/// logging; the agent must still start.
pub fn init(log_dir: &Path) -> (LogTail, LogGuard) {
    let tail = LogTail::default();
    let filter = || EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));

    // The appender prunes old files while it is built and prints an error to
    // stderr when the directory does not exist yet (first launch).
    let appender = std::fs::create_dir_all(log_dir)
        .map_err(|err| err.to_string())
        .and_then(|()| {
            RollingBuilder::new()
                .rotation(Rotation::DAILY)
                .filename_prefix("agent")
                .filename_suffix("log")
                .max_log_files(KEPT_LOG_FILES)
                .build(log_dir)
                .map_err(|err| err.to_string())
        });
    let (file_layer, file_guard, file_error) = match appender {
        Ok(appender) => {
            let (writer, guard) = tracing_appender::non_blocking(appender);
            let layer = tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(writer)
                .with_filter(filter());
            (Some(layer), Some(guard), None)
        }
        Err(err) => (None, None, Some(err)),
    };

    tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(filter()))
        .with(file_layer)
        .with(TailLayer { tail: tail.clone() }.with_filter(filter()))
        .init();

    if let Some(err) = file_error {
        tracing::error!(dir = %log_dir.display(), error = %err, "file logging disabled");
    }
    (tail, LogGuard { _file: file_guard })
}

struct TailLayer {
    tail: LogTail,
}

impl<S: Subscriber> Layer<S> for TailLayer {
    fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let metadata = event.metadata();
        self.tail.push(LogLine {
            time: OffsetDateTime::now_utc()
                .format(&Rfc3339)
                .unwrap_or_default(),
            level: level_name(*metadata.level()),
            target: metadata.target().to_owned(),
            message: visitor.finish(),
        });
    }
}

fn level_name(level: Level) -> &'static str {
    match level {
        Level::ERROR => "error",
        Level::WARN => "warn",
        Level::INFO => "info",
        // The Logs page groups trace with debug.
        Level::DEBUG | Level::TRACE => "debug",
    }
}

/// Renders `message` followed by the structured fields as `key=value`.
#[derive(Default)]
struct MessageVisitor {
    message: String,
    fields: String,
}

impl MessageVisitor {
    fn finish(self) -> String {
        match (self.message.is_empty(), self.fields.is_empty()) {
            (_, true) => self.message,
            (true, false) => self.fields,
            (false, false) => format!("{} {}", self.message, self.fields),
        }
    }

    fn push_field(&mut self, name: &str, value: std::fmt::Arguments<'_>) {
        if !self.fields.is_empty() {
            self.fields.push(' ');
        }
        let _ = write!(self.fields, "{name}={value}");
    }
}

impl Visit for MessageVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            self.push_field(field.name(), format_args!("{value}"));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            self.push_field(field.name(), format_args!("{value:?}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(message: &str) -> LogLine {
        LogLine {
            time: String::new(),
            level: "info",
            target: "test".to_owned(),
            message: message.to_owned(),
        }
    }

    #[test]
    fn tail_keeps_only_the_newest_lines_in_order() {
        let tail = LogTail::default();
        for i in 0..TAIL_CAPACITY + 3 {
            tail.push(line(&i.to_string()));
        }
        let snapshot = tail.snapshot();
        assert_eq!(snapshot.len(), TAIL_CAPACITY);
        assert_eq!(snapshot[0].message, "3");
        assert_eq!(
            snapshot[TAIL_CAPACITY - 1].message,
            (TAIL_CAPACITY + 2).to_string()
        );
    }

    #[test]
    fn live_subscribers_receive_new_lines() {
        let tail = LogTail::default();
        let mut live = tail.subscribe();
        tail.push(line("hello"));
        assert_eq!(live.try_recv().unwrap().message, "hello");
    }
}
