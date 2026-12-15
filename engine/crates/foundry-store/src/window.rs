use rusqlite::params;
use serde_json::{Value, json};

use crate::clock;
use crate::cursor::WindowCursor;
use crate::error::{Result, StoreError};
use crate::item::ReadContext;
use crate::model::Item;
use crate::projects::item_row;
use crate::store::Reader;

const DEFAULT_LIMIT: i64 = 20;
const MAX_LIMIT: i64 = 100;
const DAY_MS: i64 = 86_400_000;
const INSTANT_FORMS: &str =
    "an ISO date or a time with an offset, such as 2026-10-01 or 2026-10-01T12:00:00Z";
/// The states an item stands in, in the order `totals` lists them.
const STATES: [&str; 7] = [
    "running", "waiting", "queued", "failed", "stopped", "done", "resting",
];

/// Which items of a project to read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WindowQuery {
    /// Where the window starts: a duration counted back from `until` (`40m`, `24h`, `7d`,
    /// `2w`), a date or a time with an offset. Thirty days before `until` when absent.
    pub since: Option<String>,
    /// Where the window ends: a date or a time with an offset. Now when absent.
    pub until: Option<String>,
    /// How many items a page holds, from 1 to 100; 20 when absent.
    pub limit: Option<i64>,
    /// The `next` of the page before. It carries its window: not with `since` or `until`.
    pub after: Option<String>,
    /// Only items that stand in one of these states. Makes the read count `totals`.
    pub states: Option<Vec<String>>,
    /// Only items that count for this pack. Makes the read count `totals`.
    pub pack: Option<String>,
}

/// A date, or a time that says its offset, in the store's form.
fn instant(field: &str, value: &str, forms: &str) -> Result<String> {
    let bytes = value.as_bytes();
    let offset = bytes.len() > 10
        && bytes[10] == b'T'
        && (value.ends_with('Z') || matches!(bytes[bytes.len() - 6], b'+' | b'-'));
    (bytes.len() == 10 || offset)
        .then(|| clock::normalize(value))
        .flatten()
        .ok_or_else(|| {
            StoreError::invalid(format!(
                "{field} must be {forms}; got {}",
                Value::String(value.to_owned())
            ))
        })
}

/// The window a query names, as `(since, until)`.
///
/// Follows `resolveMetricsWindow` in the workflow contract.
fn window(query: &WindowQuery, now: &str) -> Result<(String, String)> {
    let until = match &query.until {
        None => now.to_owned(),
        Some(until) => instant("until", until, INSTANT_FORMS)?,
    };
    let until_ms = clock::to_unix_ms(&until).unwrap_or(0);
    let before = |since: &str, ms: Option<i64>| {
        ms.and_then(|ms| until_ms.checked_sub(ms))
            .and_then(clock::from_unix_ms)
            .ok_or_else(|| {
                StoreError::invalid(format!(
                    "since \"{since}\" reaches before the earliest representable date"
                ))
            })
    };
    let since = match query.since.as_deref() {
        None => before("30d", Some(30 * DAY_MS))?,
        Some(since) => {
            let unit = match since.as_bytes().last() {
                Some(b'm') => Some(60_000),
                Some(b'h') => Some(3_600_000),
                Some(b'd') => Some(DAY_MS),
                Some(b'w') => Some(7 * DAY_MS),
                _ => None,
            };
            // A unit is one ASCII letter, so what precedes it is cut on a character.
            let digits = unit.map(|_| &since[..since.len() - 1]).unwrap_or("");
            match unit {
                Some(unit) if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) => {
                    let count = digits.parse::<i64>().ok();
                    before(since, count.and_then(|count| count.checked_mul(unit)))?
                }
                _ => instant(
                    "since",
                    since,
                    &format!("a duration such as 40m, 24h, 7d or 2w, or {INSTANT_FORMS}"),
                )?,
            }
        }
    };
    if since >= until {
        return Err(StoreError::invalid("since must be before until"));
    }
    Ok((since, until))
}

impl Reader {
    /// The items of a project with an own run started in `[since, until)`, by id, after
    /// `after`, at most `limit`.
    fn window_items(
        &self,
        project_key: &str,
        since: &str,
        until: &str,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<Item>> {
        let mut statement = self.conn.prepare_cached(
            "SELECT i.* FROM items i
              WHERE i.project_key = ?1 AND (?4 IS NULL OR i.id > ?4)
                AND EXISTS (SELECT 1 FROM runs r WHERE r.item_id = i.id
                               AND r.started_at >= ?2 AND r.started_at < ?3)
              ORDER BY i.id LIMIT ?5",
        )?;
        let rows =
            statement.query_map(params![project_key, since, until, after, limit], item_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The items of the project `project_key` with a run started in the query's window,
    /// each as [`Reader::item_read`] gives it:
    /// `{ window: { since, until }, items, next, totals }`. Without `states` or `pack` the
    /// items come by id and `totals` is null. With either, every item of the window is
    /// placed, `totals` counts them by state (after the `pack` filter, before the `states`
    /// one) and the page comes most recently moved first. `next` is the cursor of the next
    /// page, or null. A query that does not read fails with [`StoreError::Invalid`], in
    /// the original words.
    pub fn items_window(
        &self,
        project_key: &str,
        query: &WindowQuery,
        ctx: &ReadContext,
    ) -> Result<Value> {
        let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(StoreError::invalid(format!(
                "limit must be a whole number from 1 to {MAX_LIMIT}"
            )));
        }
        let (since, until, after, offset) = match &query.after {
            Some(after) => {
                if query.since.is_some() || query.until.is_some() {
                    return Err(StoreError::invalid(
                        "after carries its window; do not pass since or until with it",
                    ));
                }
                let cursor = WindowCursor::decode(after, project_key)?;
                (
                    cursor.since,
                    cursor.until,
                    Some(cursor.after),
                    cursor.offset.unwrap_or(0),
                )
            }
            None => {
                let now = ctx.now.clone().unwrap_or_else(clock::now);
                let (since, until) = window(query, &now)?;
                (since, until, None, 0)
            }
        };
        let cursor = |after: &str, offset: Option<u64>| {
            WindowCursor {
                project: project_key.to_owned(),
                since: since.clone(),
                until: until.clone(),
                after: after.to_owned(),
                offset,
            }
            .encode()
        };
        self.snapshot(|reader| {
            let install = reader.install_facts()?;
            let mut items = Vec::new();
            let (next, totals) = if query.states.is_some() || query.pack.is_some() {
                let mut totals: Vec<(&str, u64)> = STATES.iter().map(|state| (*state, 0)).collect();
                let mut kept = Vec::new();
                for item in reader.window_items(project_key, &since, &until, None, -1)? {
                    let placed = reader.place_item(&item, &install, None)?;
                    if query.pack.is_some() && placed.pack != query.pack {
                        continue;
                    }
                    if let Some(total) = totals.iter_mut().find(|(state, _)| *state == placed.state)
                    {
                        total.1 += 1;
                    }
                    let wanted = query
                        .states
                        .as_ref()
                        .is_none_or(|states| states.iter().any(|state| state == placed.state));
                    if wanted {
                        let moved = placed
                            .run
                            .as_ref()
                            .map(|run| run.completed_at.as_deref().unwrap_or(&run.started_at))
                            .and_then(clock::to_unix_ms)
                            .unwrap_or(0);
                        kept.push((moved, placed));
                    }
                }
                // Stable, so items that tie keep their id order.
                kept.sort_by_key(|(moved, _)| std::cmp::Reverse(*moved));
                let from = usize::try_from(offset).unwrap_or(usize::MAX);
                let end = from.saturating_add(usize::try_from(limit).unwrap_or(0));
                for (_, placed) in kept.iter().skip(from).take(end.saturating_sub(from)) {
                    items.push(reader.read_placed(placed, &install, ctx)?);
                }
                let next = (end < kept.len()).then(|| cursor("", u64::try_from(end).ok()));
                let totals: serde_json::Map<String, Value> = totals
                    .into_iter()
                    .map(|(state, count)| (state.to_owned(), json!(count)))
                    .collect();
                (next, Value::Object(totals))
            } else {
                let listed = reader.window_items(
                    project_key,
                    &since,
                    &until,
                    after.as_deref(),
                    limit + 1,
                )?;
                let page = usize::try_from(limit).unwrap_or(0);
                for item in listed.iter().take(page) {
                    let placed = reader.place_item(item, &install, None)?;
                    items.push(reader.read_placed(&placed, &install, ctx)?);
                }
                let next = (listed.len() > page).then(|| cursor(&listed[page - 1].id, None));
                (next, Value::Null)
            };
            Ok(json!({
                "window": { "since": since, "until": until },
                "items": items,
                "next": next,
                "totals": totals,
            }))
        })
    }
}
