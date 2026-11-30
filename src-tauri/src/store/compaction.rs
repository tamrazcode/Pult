//! Post-run compaction of streaming text deltas.
//!
//! A finished run's adjacent deltas of one kind fold into one row per block, so
//! the disk transcript carries the same few rows the live feed already
//! coalesces. The retained row keeps the block's last id/seq/ts (a late
//! redelivery still dedupes against it) and the earlier rows of the block are
//! deleted. Runs never merge into each other: every statement is scoped to the
//! finished run.

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use crate::events::{merge_delta_into, Event, EventKind};
use crate::PultError;

use super::sql;

/// Payload of a stored text delta. `delta` is required, so a row without it is
/// malformed: it acts as a barrier and stays as stored for the load-time
/// notice. `startedAt` is absent on message deltas and on thought rows written
/// before block starts were recorded, so only that field defaults.
#[derive(Deserialize)]
struct DeltaPayload {
    delta: String,
    #[serde(default, rename = "startedAt")]
    started_at: Option<i64>,
}

/// `decode_event` replaces text payloads above this size with a visible
/// warning notice; compaction leaves such rows untouched instead of copying
/// and parsing them inside the terminal commit.
const MAX_DELTA_PAYLOAD_BYTES: usize = 16_000_000;

/// Same payload in storage shape: camelCase, `startedAt` omitted when absent.
#[derive(Serialize)]
struct StoredDelta<'a> {
    delta: &'a str,
    #[serde(rename = "startedAt", skip_serializing_if = "Option::is_none")]
    started_at: Option<i64>,
}

/// One merged block: `first_seq` is the first row to delete, `last` the row
/// that is kept and whose payload holds the folded text.
struct Block {
    first_seq: i64,
    last: Event,
}

/// Finishes `current`: only blocks that folded at least two rows enter the
/// plan, so a singleton delta is never copied or rewritten.
fn seal_block(current: &mut Option<Block>, plan: &mut Vec<Block>) {
    if let Some(block) = current.take() {
        if block.first_seq != block.last.seq as i64 {
            plan.push(block);
        }
    }
}

/// Folds adjacent text deltas of `run_id` into one row per block. Must run
/// inside the caller's write transaction. Only rows returned by the text-only
/// SELECT are deleted or rewritten; tool/image payloads are never read.
pub(crate) fn compact_run_deltas(conn: &Connection, run_id: &str) -> Result<(), PultError> {
    let mut plan: Vec<Block> = Vec::new();
    // Read and fold first: the SELECT cursor is closed before any row is
    // updated, so no write happens on a live cursor.
    {
        let mut stmt = conn
            .prepare(
                "SELECT id, seq, ts, kind, payload FROM events
                 WHERE run_id = ?1 AND kind IN ('agent_message_delta', 'agent_thought_delta')
                 ORDER BY seq ASC",
            )
            .map_err(|e| sql("compact_run_deltas prepare", e))?;
        let mut rows = stmt
            .query(params![run_id])
            .map_err(|e| sql("compact_run_deltas query", e))?;
        let mut current: Option<Block> = None;
        while let Some(row) = rows.next().map_err(|e| sql("compact_run_deltas row", e))? {
            let id: String = row.get(0).map_err(|e| sql("compact_run_deltas id", e))?;
            let seq: i64 = row.get(1).map_err(|e| sql("compact_run_deltas seq", e))?;
            let ts: i64 = row.get(2).map_err(|e| sql("compact_run_deltas ts", e))?;
            let kind: String = row.get(3).map_err(|e| sql("compact_run_deltas kind", e))?;
            // Borrowed text and a size gate before parsing: a huge malformed
            // row is neither copied out of SQLite nor decoded.
            let payload = row
                .get_ref(4)
                .map_err(|e| sql("compact_run_deltas payload", e))?
                .as_str()
                .ok()
                .filter(|payload| payload.len() <= MAX_DELTA_PAYLOAD_BYTES);
            let next =
                payload.and_then(|payload| decode_delta(&id, run_id, seq, ts, &kind, payload));
            let Some(next) = next else {
                // A malformed delta is a barrier: it stays as stored and no
                // block reaches across it. Gaps fail the seq+1 check inside
                // merge_delta_into and split blocks the same way.
                seal_block(&mut current, &mut plan);
                continue;
            };
            if let Some(block) = current.as_mut() {
                if merge_delta_into(&mut block.last, &next) {
                    continue;
                }
            }
            seal_block(&mut current, &mut plan);
            current = Some(Block {
                first_seq: next.seq as i64,
                last: next,
            });
        }
        seal_block(&mut current, &mut plan);
    }

    let mut delete = conn
        .prepare(
            "DELETE FROM events WHERE run_id = ?1 AND kind = ?2 AND seq >= ?3 AND seq < ?4",
        )
        .map_err(|e| sql("compact_run_deltas prepare delete", e))?;
    let mut update = conn
        .prepare("UPDATE events SET payload = ?1 WHERE id = ?2 AND run_id = ?3")
        .map_err(|e| sql("compact_run_deltas prepare update", e))?;
    for block in plan {
        let last_seq = block.last.seq as i64;
        let kind = match &block.last.kind {
            EventKind::AgentMessageDelta { .. } => "agent_message_delta",
            EventKind::AgentThoughtDelta { .. } => "agent_thought_delta",
            _ => unreachable!("compaction plan holds only text deltas"),
        };
        // The delete range stops before last_seq, so the retained row survives
        // for its payload rewrite.
        let payload = encode_payload(&block.last)?;
        delete
            .execute(params![run_id, kind, block.first_seq, last_seq])
            .map_err(|e| sql("compact_run_deltas delete", e))?;
        let updated = update
            .execute(params![payload, block.last.id, run_id])
            .map_err(|e| sql("compact_run_deltas update", e))?;
        if updated != 1 {
            return Err(PultError::store(format!(
                "compact_run_deltas: retained row {} missing for run {run_id}",
                block.last.id
            )));
        }
    }
    Ok(())
}

/// Rebuilds one stored text delta. `None` marks a malformed row, which acts as
/// a barrier instead of aborting the whole terminal commit.
fn decode_delta(
    id: &str,
    run_id: &str,
    seq: i64,
    ts: i64,
    kind: &str,
    payload: &str,
) -> Option<Event> {
    let seq = u64::try_from(seq).ok()?;
    let payload: DeltaPayload = serde_json::from_str(payload).ok()?;
    let kind = match kind {
        "agent_message_delta" => EventKind::AgentMessageDelta {
            delta: payload.delta,
        },
        "agent_thought_delta" => EventKind::AgentThoughtDelta {
            delta: payload.delta,
            started_at: payload.started_at,
        },
        _ => return None,
    };
    Some(Event {
        id: id.to_string(),
        run_id: run_id.to_string(),
        seq,
        ts,
        kind,
    })
}

/// Serializes the retained row's payload in the same shape append writes.
fn encode_payload(event: &Event) -> Result<String, PultError> {
    let stored = match &event.kind {
        EventKind::AgentMessageDelta { delta } => StoredDelta {
            delta,
            started_at: None,
        },
        EventKind::AgentThoughtDelta { delta, started_at } => StoredDelta {
            delta,
            started_at: *started_at,
        },
        _ => {
            return Err(PultError::store(
                "compact_run_deltas: encoded a non-delta event",
            ))
        }
    };
    serde_json::to_string(&stored)
        .map_err(|e| PultError::store(format!("compact_run_deltas encode payload: {e}")))
}
