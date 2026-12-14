use serde_json::Value;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::{
    fmt, fmt::MakeWriter, layer::SubscriberExt, util::SubscriberInitExt, EnvFilter,
};

pub struct LoggingGuards {
    pub _file_guard: WorkerGuard,
}

/// Strips the volatile `timestamp` field from JSON log lines so consecutive
/// identical events are detected cleanly regardless of when they occurred.
fn normalize_log_line(line: &str) -> String {
    let trimmed = line.trim();
    if let Ok(Value::Object(mut map)) = serde_json::from_str::<Value>(trimmed) {
        map.remove("timestamp");
        return Value::Object(map).to_string();
    }
    trimmed.to_string()
}

/// A `MakeWriter` wrapper that only emits a log line when its normalized content
/// differs from the previous written line.
#[derive(Clone)]
pub struct ChangeOnlyMakeWriter<M> {
    inner: M,
    last_payload: Arc<Mutex<Option<String>>>,
}

impl<M> ChangeOnlyMakeWriter<M> {
    pub fn new(inner: M) -> Self {
        Self {
            inner,
            last_payload: Arc::new(Mutex::new(None)),
        }
    }
}

impl<'a, M> MakeWriter<'a> for ChangeOnlyMakeWriter<M>
where
    M: MakeWriter<'a> + 'a,
{
    type Writer = ChangeOnlyWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        ChangeOnlyWriter {
            inner: self.inner.make_writer(),
            last_payload: Arc::clone(&self.last_payload),
            buf: Vec::with_capacity(256),
        }
    }
}

pub struct ChangeOnlyWriter<W: Write> {
    inner: W,
    last_payload: Arc<Mutex<Option<String>>>,
    buf: Vec<u8>,
}

impl<W: Write> ChangeOnlyWriter<W> {
    fn flush_complete_lines(&mut self, flush_trailing: bool) -> io::Result<()> {
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line_bytes: Vec<u8> = self.buf.drain(..=pos).collect();
            self.emit_if_changed(&line_bytes)?;
        }
        if flush_trailing && !self.buf.is_empty() {
            let tail = std::mem::take(&mut self.buf);
            self.emit_if_changed(&tail)?;
        }
        Ok(())
    }

    fn emit_if_changed(&mut self, bytes: &[u8]) -> io::Result<()> {
        let text = String::from_utf8_lossy(bytes);
        if text.trim().is_empty() {
            return Ok(());
        }
        let norm = normalize_log_line(&text);
        let mut last = self.last_payload.lock().unwrap();
        if last.as_deref() == Some(norm.as_str()) {
            return Ok(());
        }
        *last = Some(norm);
        drop(last);
        self.inner.write_all(bytes)
    }
}

impl<W: Write> Write for ChangeOnlyWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(buf);
        self.flush_complete_lines(false)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_complete_lines(true)?;
        self.inner.flush()
    }
}

impl<W: Write> Drop for ChangeOnlyWriter<W> {
    fn drop(&mut self) {
        let _ = self.flush_complete_lines(true);
    }
}

/// Initializes structured logging to both stdout (human-readable) and a rolling daily log file.
/// File logs (`delta-bot.log.*`) suppress consecutive identical lines unless fields/message change.
pub fn init_logging(log_dir: &Path, log_level: &str) -> anyhow::Result<LoggingGuards> {
    fs::create_dir_all(log_dir)?;
    let file_appender = tracing_appender::rolling::daily(log_dir, "delta-bot.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
    let dedup_file_writer = ChangeOnlyMakeWriter::new(non_blocking);

    let env_filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(format!("delta_trading_bot={log_level},info")));

    let stdout_layer = fmt::layer()
        .with_target(false)
        .with_thread_ids(false)
        .compact();

    let file_layer = fmt::layer()
        .json()
        .with_writer(dedup_file_writer)
        .with_ansi(false);

    tracing_subscriber::registry()
        .with(env_filter)
        .with(stdout_layer)
        .with(file_layer)
        .try_init()
        .ok();

    Ok(LoggingGuards {
        _file_guard: guard,
    })
}

/// Redacts sensitive headers/tokens if any external error message echoes them.
pub fn redact_secrets(text: &str, api_key: &str, api_secret: &str) -> String {
    let mut sanitized = text.to_string();
    if !api_secret.is_empty() {
        sanitized = sanitized.replace(api_secret, "[REDACTED_SECRET]");
    }
    if !api_key.is_empty() {
        sanitized = sanitized.replace(api_key, "[REDACTED_KEY]");
    }
    sanitized
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct SharedBuf(Arc<Mutex<Vec<u8>>>);

    struct BufWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for BufWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for SharedBuf {
        type Writer = BufWriter;
        fn make_writer(&'a self) -> Self::Writer {
            BufWriter(Arc::clone(&self.0))
        }
    }

    #[test]
    fn test_change_only_writer_deduplicates_identical_json_lines() {
        let buf = SharedBuf::default();
        let make = ChangeOnlyMakeWriter::new(buf.clone());

        let l1 = r#"{"timestamp":"2026-12-06T19:52:15Z","level":"INFO","fields":{"message":"Account Balance Synchronized","wallet_balance":2.11},"target":"bot"}"#;
        let l2 = r#"{"timestamp":"2026-12-06T19:52:25Z","level":"INFO","fields":{"message":"Account Balance Synchronized","wallet_balance":2.11},"target":"bot"}"#;
        let l3 = r#"{"timestamp":"2026-12-06T19:52:35Z","level":"INFO","fields":{"message":"Account Balance Synchronized","wallet_balance":2.25},"target":"bot"}"#;
        let l4 = r#"{"timestamp":"2026-12-06T19:52:45Z","level":"INFO","fields":{"message":"Account Balance Synchronized","wallet_balance":2.25},"target":"bot"}"#;

        for line in [l1, l2, l3, l4] {
            let mut w = make.make_writer();
            writeln!(w, "{line}").unwrap();
        }

        let written = String::from_utf8(buf.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<&str> = written.lines().collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("2.11"));
        assert!(lines[1].contains("2.25"));
    }
}
