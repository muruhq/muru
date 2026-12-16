//! The layout of muructl's tracing output (section 11.8): the same as
//! Muru's other lines, `muru: ` and the message, the level named only when
//! it is not info, the event's fields in brackets after the message, and
//! the full time in front when the stream is stamped.

use std::fmt;
use std::time::SystemTime;

use muru_common::log::{Stream, full, identity, json, json_string, stamped};
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields};
use tracing_subscriber::registry::LookupSpan;

/// The event format installed on muructl's subscriber, which writes to
/// standard error.
pub struct Layout;

impl<S, N> FormatEvent<S, N> for Layout
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _context: &FmtContext<'_, S, N>,
        mut writer: Writer<'_>,
        event: &Event<'_>,
    ) -> fmt::Result {
        let level = match *event.metadata().level() {
            Level::ERROR => "error: ",
            Level::WARN => "warning: ",
            Level::DEBUG => "debug: ",
            Level::TRACE => "trace: ",
            Level::INFO => "",
        };

        let mut fields = Fields::default();
        event.record(&mut fields);

        // A JSON line is the record alone, with the time inside it and
        // the pod's fields at its end as every JSON line has (issue 1372).

        if json() {
            return writer.write_str(&record(
                event.metadata().level(),
                &fields,
                SystemTime::now(),
                identity(),
            ));
        }

        if stamped(Stream::Stderr) {
            write!(writer, "{} ", full(SystemTime::now()))?;
        }

        write!(writer, "muru: {level}{}", fields.message)?;

        if !fields.rest.is_empty() {
            write!(writer, " ({})", fields.rest.join(", "))?;
        }

        writeln!(writer)
    }
}

/// An event as one JSON record on a line: the time, the kind every line
/// of Muru's own has, the level, the message, the event's fields, and
/// `identity`, the pod's fields ready to append.
fn record(level: &Level, fields: &Fields, time: SystemTime, identity: &str) -> String {
    let name = match *level {
        Level::ERROR => "error",
        Level::WARN => "warning",
        Level::INFO => "info",
        Level::DEBUG => "debug",
        Level::TRACE => "trace",
    };

    let mut record = format!(
        "{{\"time\":\"{}\",\"kind\":\"muru\",\"level\":\"{name}\",\"message\":{}",
        full(time),
        json_string(&fields.message)
    );

    for (field, value) in &fields.pairs {
        record.push_str(&format!(",{}:{}", json_string(field), json_string(value)));
    }

    record.push_str(identity);
    record.push_str("}\n");
    record
}

/// An event's message and its other fields, as `name=value` and as pairs.
#[derive(Default)]
struct Fields {
    message: String,
    rest: Vec<String>,
    pairs: Vec<(String, String)>,
}

impl Fields {
    fn add(&mut self, field: &Field, value: String) {
        if field.name() == "message" {
            self.message = value;
        } else {
            self.rest.push(format!("{}={value}", field.name()));
            self.pairs.push((field.name().to_owned(), value));
        }
    }
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.add(field, value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        self.add(field, format!("{value:?}"));
    }
}

/// Standard error, or standard output when every line goes there, for
/// the subscriber's writer.
pub struct Routed;

impl std::io::Write for Routed {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        muru_common::log::write(Stream::Stderr, bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use tracing_subscriber::fmt::MakeWriter;

    use super::*;

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("poisoned").extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Captured {
        type Writer = Captured;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    #[test]
    fn a_json_record_ends_with_the_pods_fields() {
        let fields = Fields {
            message: "the release is \"draining\"".to_owned(),
            rest: vec!["subject=shop@r2".to_owned()],
            pairs: vec![("subject".to_owned(), "shop@r2".to_owned())],
        };

        assert_eq!(
            record(
                &Level::WARN,
                &fields,
                SystemTime::UNIX_EPOCH,
                ",\"pod\":\"shop-1\""
            ),
            "{\"time\":\"1970-01-01T00:00:00.000Z\",\"kind\":\"muru\",\"level\":\"warning\",\
             \"message\":\"the release is \\\"draining\\\"\",\"subject\":\"shop@r2\",\
             \"pod\":\"shop-1\"}\n"
        );
    }

    #[test]
    fn events_read_like_muru_lines() {
        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .event_format(Layout)
            .with_writer(captured.clone())
            .finish();

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(pid = 42, "re-adopted the edge");
            let subject = "shop@r2";
            tracing::warn!(%subject, "the release is draining");
            tracing::error!("recording an event failed");
        });
        let text = String::from_utf8(captured.0.lock().expect("poisoned").clone()).expect("utf-8");

        // The full time is in front when the test's standard error is a
        // file, as when a run's output is kept, and not when it is a pipe
        // or a terminal (issue 1000).

        let lines: Vec<&str> = text
            .lines()
            .map(|line| match stamped(Stream::Stderr) {
                true => {
                    let (time, rest) = line.split_once(' ').expect("a time in front");
                    assert!(time.ends_with('Z') && time.contains('T'), "{line}");
                    rest
                }
                false => line,
            })
            .collect();

        assert_eq!(
            lines,
            [
                "muru: re-adopted the edge (pid=42)",
                "muru: warning: the release is draining (subject=shop@r2)",
                "muru: error: recording an event failed",
            ]
        );
    }
}
