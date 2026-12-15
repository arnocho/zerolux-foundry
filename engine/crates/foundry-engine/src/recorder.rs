use crate::required;
use foundry_forge::{ForgeFuture, MergeFacts, MergeRecord, OperationAudit, RunRecorder};
use foundry_store::{FromRun, Item, NewEvent, NewMerge, Tx, Writer};
use serde_json::json;

/// The CLI's forge journal, bound to the calling node path.
pub struct Recorder {
    /// Single-writer handle.
    pub writer: Writer,
    /// Full path including any include prefix.
    pub node: String,
}
fn item(tx: &Tx<'_>, from: &FromRun) -> foundry_store::Result<Option<Item>> {
    let run = required(tx.run(&from.run_id)?, "run")?;
    run.item_id
        .map(|id| tx.item(&id))
        .transpose()
        .map(Option::flatten)
}
impl RunRecorder for Recorder {
    fn before_merge<'a>(
        &'a self,
        id: &'a str,
        pr: &'a foundry_forge::ItemRef,
        head: &'a str,
        forge: &'a dyn foundry_forge::Forge,
    ) -> ForgeFuture<'a, Result<(), String>> {
        Box::pin(crate::merge::authorize(self, id, pr, head, forge))
    }
    fn record_audit<'a>(
        &'a self,
        id: &'a str,
        audit: &'a OperationAudit,
    ) -> ForgeFuture<'a, Result<(), String>> {
        let mut data = json!(audit);
        data["integration"] = json!("forge");
        let event = NewEvent::new("integration_operation")
            .run(id)
            .node(&self.node)
            .data(data);
        Box::pin(async move {
            self.writer
                .transact(move |tx| tx.append_event(event).map(|_| ()))
                .map_err(|e| e.to_string())
        })
    }
    fn record_change<'a>(
        &'a self,
        id: &'a str,
        change: &'a str,
    ) -> ForgeFuture<'a, Result<(), String>> {
        let from = FromRun {
            run_id: id.into(),
            node_path: self.node.clone(),
        };
        let change = change.to_owned();
        Box::pin(async move {
            self.writer
                .transact(move |tx| {
                    if let Some(i) = item(tx, &from)? {
                        tx.record_change(&i.project_key, &i.key, &change, Some(&from))?;
                    }
                    Ok(())
                })
                .map_err(|e| e.to_string())
        })
    }
    fn record_merge<'a>(
        &'a self,
        id: &'a str,
        facts: &'a MergeFacts,
    ) -> ForgeFuture<'a, Result<MergeRecord, String>> {
        let from = FromRun {
            run_id: id.into(),
            node_path: self.node.clone(),
        };
        let facts = facts.clone();
        Box::pin(async move {
            self.writer
                .transact(move |tx| {
                    let Some(i) = item(tx, &from)? else {
                        return Ok(MergeRecord::NoItem);
                    };
                    let Some(at) = facts.at else {
                        return Ok(MergeRecord::NoMergeTime);
                    };
                    let merge = NewMerge {
                        change: facts.change.clone(),
                        commit: facts.commit,
                        merged_at: at,
                        via: "forge".into(),
                        from_run: Some(from.clone()),
                    };
                    let Some((existing, new)) = tx.record_merge(&i.project_key, &i.key, merge)?
                    else {
                        return Ok(MergeRecord::NoItem);
                    };
                    if existing.change != facts.change {
                        return Ok(MergeRecord::AlreadyRecorded);
                    }
                    if let Some(landing) = tx.item_landing(&i.id)? {
                        return Ok(if landing.branch != facts.branch {
                            MergeRecord::LandingKept
                        } else if new {
                            MergeRecord::Recorded
                        } else {
                            MergeRecord::AlreadyRecorded
                        });
                    }
                    tx.record_landing(&i.project_key, &i.key, &facts.branch, Some(&from))?;
                    Ok(MergeRecord::Recorded)
                })
                .map_err(|e| e.to_string())
        })
    }
}
