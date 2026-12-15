//! Attention SSE snapshot and journal tail (workflows/src/attention-watch.ts).
use super::*;
use axum::{
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use std::{
    collections::{BTreeMap, VecDeque},
    convert::Infallible,
    time::Duration,
};

struct Feed {
    a: Api,
    project: Option<String>,
    previous: BTreeMap<String, Value>,
    lines: VecDeque<Event>,
    cursor: i64,
}
impl Feed {
    fn push(&mut self, v: Value, commit: bool) {
        let e = Event::default().data(v.to_string());
        self.lines.push_back(if commit {
            e.id(self.cursor.to_string())
        } else {
            e
        })
    }
    fn reconcile(&mut self, snapshot: bool) -> Result<()> {
        let r = self.a.engine.store.reader()?;
        let view = r.attention(self.project.as_deref())?;
        let mut current = BTreeMap::new();
        let cursor = self.cursor.to_string();
        for v in view["items"].as_array().into_iter().flatten() {
            if let Some(key) = v["ref"].as_str() {
                if self.previous.get(key) != Some(v) {
                    self.push(json!({"type":"attention","project":v["project"],"snapshot":snapshot,"item":v,"cursor":cursor}),false)
                }
                current.insert(key.to_owned(), v.clone());
            }
        }
        for (k, v) in std::mem::replace(&mut self.previous, current) {
            if !self.previous.contains_key(&k) {
                let reason = if let Some(id) = k.strip_prefix("ask:")
                    && r.ask(id)?
                        .is_some_and(|a| matches!(a.closed, Some(db::AskClosure::Answered { .. })))
                {
                    "answered"
                } else {
                    "withdrawn"
                };
                self.push(json!({"type":"resolved","project":v["project"],"ref":k,"cursor":cursor,"reason":reason}),false)
            }
        }
        Ok(())
    }
    fn tick(&mut self) -> Result<()> {
        let r = self.a.engine.store.reader()?;
        let events = r.events_after(self.cursor, 256)?;
        if events.is_empty() {
            return Ok(());
        }
        for e in events {
            self.cursor = e.seq;
            let kind = match e.kind.as_str() {
                "workflow_cancelled" | "workflow_completed" | "workflow_failed" => "terminal",
                "workflow_resumed" => "resumed",
                "workflow_notice" => "notice",
                _ => continue,
            };
            let Some(id) = e.run_id else { continue };
            let Some(run) = r.run(&id)? else { continue };
            if self.project.is_some() && run.project_id != self.project {
                continue;
            }
            self.push(json!({"type":kind,"runId":id,"workflow":run.workflow,"status":run.status.as_str(),"outcome":run.outcome,"cursor":self.cursor.to_string()}),false)
        }
        self.reconcile(false)?;
        self.push(
            json!({"type":"bookmark","cursor":self.cursor.to_string()}),
            true,
        );
        Ok(())
    }
}
pub(super) async fn stream(
    State(a): State<Api>,
    headers: HeaderMap,
    RawQuery(q): RawQuery,
) -> Result<Response> {
    let project = Params::new(q)
        .get("project")
        .map(|k| a.project(k).map(|p| p.project.id.clone()))
        .transpose()?;
    let latest = a.engine.store.reader()?.last_event_seq()?;
    let cursor = headers
        .get("last-event-id")
        .and_then(|h| h.to_str().ok())
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|n| (0..=latest).contains(n))
        .unwrap_or(latest);
    let mut feed = Feed {
        a,
        project,
        cursor,
        previous: Default::default(),
        lines: Default::default(),
    };
    feed.reconcile(true)?;
    feed.push(json!({"type":"ready","cursor":cursor.to_string()}), true);
    let stream = futures_util::stream::unfold(feed, |mut state| async move {
        loop {
            if let Some(e) = state.lines.pop_front() {
                return Some((Ok::<_, Infallible>(e), state));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            state = tokio::task::spawn_blocking(move || {
                state.tick().ok()?;
                Some(state)
            })
            .await
            .ok()??;
        }
    });
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}
