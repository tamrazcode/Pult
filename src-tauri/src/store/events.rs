//! Append-only event log persistence and thread JSONL export.
//!
//! Column mapping: `id`/`run_id`/`seq`/`ts` are stored directly; `kind` holds
//! the serde enum tag (e.g. "tool_call") and `payload` the JSON of the payload
//! value. Reconstruction reassembles the tagged JSON and deserializes through
//! serde, so round-trips are lossless.

use rusqlite::{params, Row};

use crate::events::Event;
use crate::PultError;

use super::{sql, Store};

/// Raw columns of one stored event, in SELECT order.
type EventRow = (String, String, i64, i64, String, String);

impl Store {
    /// Appends an event. A duplicate (run_id, seq) is an error — the log is
    /// append-only and never overwritten.
    pub fn append_event(&self, event: &Event) -> Result<(), PultError> {
        let (kind, payload) = split_kind(event)?;
        self.with_conn(|conn| {
            match conn.execute(
                "INSERT INTO events (id, run_id, seq, ts, kind, payload)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    event.id,
                    event.run_id,
                    event.seq as i64,
                    event.ts,
                    kind,
                    payload
                ],
            ) {
                Ok(_) => Ok(()),
                Err(e) if is_unique_violation(&e) => Err(PultError::store(format!(
                    "append_event: duplicate (run_id, seq) = ({}, {})",
                    event.run_id, event.seq
                ))),
                Err(e) => Err(sql("append_event insert", e)),
            }
        })
    }

    /// Appends a batch of events in ONE transaction: a failure rolls the whole
    /// batch back, so the log never contains a prefix of a turn update.
    pub fn append_events_batch(&self, events: &[Event]) -> Result<(), PultError> {
        if events.is_empty() {
            return Ok(());
        }
        let rows = events
            .iter()
            .map(split_kind)
            .collect::<Result<Vec<_>, _>>()?;
        self.with_conn(|conn| {
            let tx = conn
                .unchecked_transaction()
                .map_err(|e| sql("append_events_batch begin", e))?;
            for (event, (kind, payload)) in events.iter().zip(rows) {
                tx.execute(
                    "INSERT INTO events (id, run_id, seq, ts, kind, payload)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        event.id,
                        event.run_id,
                        event.seq as i64,
                        event.ts,
                        kind,
                        payload
                    ],
                )
                .map_err(|e| {
                    if is_unique_violation(&e) {
                        PultError::store(format!(
                            "append_event: duplicate (run_id, seq) = ({}, {})",
                            event.run_id, event.seq
                        ))
                    } else {
                        sql("append_events_batch insert", e)
                    }
                })?;
            }
            tx.commit()
                .map_err(|e| sql("append_events_batch commit", e))
        })
    }

    /// Every event of a thread across its runs, ordered by run `idx` then `seq`.
    pub fn load_thread_events(&self, thread_id: &str) -> Result<Vec<Event>, PultError> {
        self.with_read_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT e.id, e.run_id, e.seq, e.ts, e.kind, e.payload
                     FROM events AS e JOIN runs AS r ON r.id = e.run_id
                     WHERE r.thread_id = ?1
                     ORDER BY r.idx ASC, e.seq ASC",
                )
                .map_err(|e| sql("load_thread_events prepare", e))?;
            let rows = stmt
                .query_map([thread_id], event_row)
                .map_err(|e| sql("load_thread_events query", e))?;
            read_events(rows, "load_thread_events row")
        })
    }

    /// The next per-run sequence number: MAX(seq) + 1, or 0 for an empty run.
    pub fn next_seq(&self, run_id: &str) -> Result<u64, PultError> {
        self.with_conn(|conn| {
            let next: i64 = conn
                .query_row(
                    "SELECT COALESCE(MAX(seq), -1) + 1 FROM events WHERE run_id = ?1",
                    [run_id],
                    |row| row.get(0),
                )
                .map_err(|e| sql("next_seq select", e))?;
            Ok(next as u64)
        })
    }

    /// Every event of one run, ordered by `seq`.
    pub fn load_events(&self, run_id: &str) -> Result<Vec<Event>, PultError> {
        self.with_read_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT id, run_id, seq, ts, kind, payload FROM events
                     WHERE run_id = ?1 ORDER BY seq ASC",
                )
                .map_err(|e| sql("load_events prepare", e))?;
            let rows = stmt
                .query_map([run_id], event_row)
                .map_err(|e| sql("load_events query", e))?;
            read_events(rows, "load_events row")
        })
    }

    /// One JSON object per line — the full `Event` serialization — for every
    /// event across the thread's runs, ordered by run `idx` then `seq`.
    /// Unknown threads export as an empty string.
    pub fn export_thread_jsonl(&self, thread_id: &str) -> Result<String, PultError> {
        self.with_read_conn(|conn| {
            let mut stmt = conn
                .prepare(
                    "SELECT e.id, e.run_id, e.seq, e.ts, e.kind, e.payload
                     FROM events AS e JOIN runs AS r ON r.id = e.run_id
                     WHERE r.thread_id = ?1
                     ORDER BY r.idx ASC, e.seq ASC",
                )
                .map_err(|e| sql("export_thread_jsonl prepare", e))?;
            let rows = stmt
                .query_map([thread_id], event_row)
                .map_err(|e| sql("export_thread_jsonl query", e))?;
            let events = read_events(rows, "export_thread_jsonl row")?;
            let mut lines = Vec::with_capacity(events.len());
            for event in &events {
                let line = serde_json::to_string(event)
                    .map_err(|e| PultError::store(format!("export_thread_jsonl encode: {e}")))?;
                lines.push(line);
            }
            Ok(lines.join("\n"))
        })
    }
}

/// Splits an `EventKind` into its stored columns: the serde tag ("tool_call")
/// and the payload JSON.
pub(crate) fn split_kind(event: &Event) -> Result<(String, String), PultError> {
    let value = serde_json::to_value(&event.kind).map_err(|e| {
        PultError::store(format!("append_event encode kind (id {}): {e}", event.id))
    })?;
    let kind = value["kind"]
        .as_str()
        .ok_or_else(|| {
            PultError::store(format!("append_event: event {} has no kind tag", event.id))
        })?
        .to_string();
    let payload = serde_json::to_string(value.get("payload").unwrap_or(&serde_json::Value::Null))
        .map_err(|e| {
        PultError::store(format!(
            "append_event encode payload (id {}): {e}",
            event.id
        ))
    })?;
    Ok((kind, payload))
}

/// Duplicate (run_id, seq) or duplicate event id — both are append conflicts.
fn is_unique_violation(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(rusqlite::ErrorCode::ConstraintViolation)
    )
}

fn event_row(row: &Row<'_>) -> rusqlite::Result<EventRow> {
    Ok((
        row.get(0)?,
        row.get(1)?,
        row.get(2)?,
        row.get(3)?,
        row.get(4)?,
        row.get(5)?,
    ))
}

fn read_events(
    rows: impl Iterator<Item = rusqlite::Result<EventRow>>,
    action: &str,
) -> Result<Vec<Event>, PultError> {
    let mut events = Vec::new();
    for row in rows {
        let (id, run_id, seq, ts, kind, payload) = row.map_err(|e| sql(action, e))?;
        events.push(decode_event(id, run_id, seq, ts, &kind, &payload)?);
    }
    Ok(events)
}

/// Rebuilds an `Event` from stored columns. The kind tag and payload JSON are
/// decoded straight into the typed `EventKind`: no intermediate
/// `serde_json::Value` of the payload or of the tagged event is built.
fn decode_event(
    id: String,
    run_id: String,
    seq: i64,
    ts: i64,
    kind: &str,
    payload: &str,
) -> Result<Event, PultError> {
    let seq = u64::try_from(seq)
        .map_err(|_| PultError::store(format!("decode event seq (id {id}): {seq} is not a u64")))?;
    // A historical row that no longer fits the event model must not kill the
    // whole thread: replace only that row with a visible notice.
    let notice = |reason: &str| Event {
        id: id.clone(),
        run_id: run_id.clone(),
        seq,
        ts,
        kind: crate::events::EventKind::Notice {
            level: "warning".to_string(),
            message: format!("A historical event could not be read ({reason})."),
        },
    };
    // Multi-megabyte image/tool rows are rare; parse the normal ones directly.
    // The UI cap trims what is actually sent to the WebView.
    if payload.len() > 16_000_000 {
        return Ok(notice("payload too large"));
    }
    let raw: &serde_json::value::RawValue = serde_json::from_str(payload)
        .map_err(|e| PultError::store(format!("decode event payload (id {id}): {e}")))?;
    match <crate::events::EventKind as serde::Deserialize>::deserialize(
        serde::de::value::MapAccessDeserializer::new(TaggedPayload {
            kind: Some(kind),
            payload: Some(raw),
        }),
    ) {
        Ok(kind) => Ok(Event {
            id,
            run_id,
            seq,
            ts,
            kind,
        }),
        Err(err) => Ok(notice(&format!("{kind}: {err}"))),
    }
}

/// The `{ kind, payload }` map the internally tagged `EventKind` expects, with
/// the payload borrowed from SQLite's text instead of parsed into a `Value`.
struct TaggedPayload<'a> {
    kind: Option<&'a str>,
    payload: Option<&'a serde_json::value::RawValue>,
}

impl<'de> serde::de::MapAccess<'de> for TaggedPayload<'de> {
    type Error = serde_json::Error;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
    where
        K: serde::de::DeserializeSeed<'de>,
    {
        let key = if self.kind.is_some() {
            "kind"
        } else if self.payload.is_some() {
            "payload"
        } else {
            return Ok(None);
        };
        seed.deserialize(serde::de::value::StrDeserializer::<serde_json::Error>::new(
            key,
        ))
        .map(Some)
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
    where
        V: serde::de::DeserializeSeed<'de>,
    {
        if let Some(kind) = self.kind.take() {
            seed.deserialize(serde::de::value::StrDeserializer::<serde_json::Error>::new(
                kind,
            ))
        } else if let Some(payload) = self.payload.take() {
            seed.deserialize(&mut serde_json::Deserializer::from_str(payload.get()))
        } else {
            Err(serde::de::Error::custom(
                "tagged event payload has no remaining field",
            ))
        }
    }
}
