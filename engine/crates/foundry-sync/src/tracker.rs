use super::*;
const STATUS: &str = "<!-- foundry-item-status -->";
fn line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn cell(s: &str) -> String {
    line(s).replace('|', "\\|")
}
fn ask_body(a: &Ask, marker: &str) -> String {
    let context = a
        .context
        .split('\n')
        .map(|l| format!("> {l}"))
        .collect::<Vec<_>>()
        .join("\n");
    let options = a
        .options
        .iter()
        .map(|o| format!("- `{}`: {} Cost: {}", o.id, line(&o.does), line(&o.cost)))
        .collect::<Vec<_>>()
        .join("\n");
    let rec = match &a.recommendation {
        Some(r) => format!("Recommended: `{}`. {}", r.option, line(&r.why)),
        None => format!(
            "No recommendation: {}",
            line(
                a.no_recommendation
                    .as_deref()
                    .unwrap_or("choose an option.")
            )
        ),
    };
    let reference = a.attention_ref();
    format!(
        "{marker}\n**Foundry** has a question on this item, from the `{}` stage.\n\n**{}**\n\n{context}\n\nOptions:\n{options}\n\n{rec}\n\nAnswer with `foundry workflow answer --ref {reference} --choose <option>`, or in your own words with `--choose other --text \"<answer>\"`. Withdraw it with `foundry workflow answer --withdraw {reference}`.\n",
        a.workflow,
        line(&a.question)
    )
}

impl Syncer {
    async fn publish(
        &self,
        sub: &SubjectRef,
        marker: &str,
        body: &str,
        rows: Vec<(String, String)>,
        report: &mut Report,
    ) -> Result<()> {
        let destination = format!("tracker:{}", sub.item.repo.path);
        let mut owed = vec![];
        for (r, k) in rows {
            if !self
                .engine
                .store
                .reader()?
                .notice_sent(&r, &destination, &k)?
            {
                owed.push((r, k))
            }
        }
        if owed.is_empty() {
            return Ok(());
        }
        match self.forge.workitem_comment_upsert(sub, marker, body).await {
            Ok(_) => {
                self.engine.store.transact(move |tx| {
                    for (r, k) in owed {
                        tx.record_notice(&r, &destination, &k, false)?;
                    }
                    Ok(())
                })?;
                report.comments += 1;
            }
            Err(_) => report.errors += 1,
        }
        Ok(())
    }
    pub(super) async fn track(
        &self,
        sub: &SubjectRef,
        item: &Item,
        runs: &[Run],
        asks: &[Ask],
        report: &mut Report,
    ) -> Result<()> {
        if runs.is_empty() {
            return Ok(());
        }
        let live = runs.iter().any(|r| !r.status.is_terminal());
        let change = self
            .engine
            .store
            .reader()?
            .item_change(&item.id)?
            .map_or_else(String::new, |c| {
                format!("\nProposed change: {}\n", c.change)
            });
        let phrase = if live {
            "is working on"
        } else {
            "has no stage in progress on"
        };
        let mut table = format!(
            "{STATUS}\n**Foundry** {phrase} this item.\n\n| Stage | Status | Outcome |\n| --- | --- | --- |\n"
        );
        let mut rows = vec![];
        for r in runs {
            let terminal = r.status.is_terminal();
            let status = if terminal {
                r.status.as_str()
            } else {
                "in progress"
            };
            table.push_str(&format!(
                "| {} | {status} | {} |\n",
                cell(&r.workflow),
                cell(r.outcome.as_deref().unwrap_or(""))
            ));
            let resumes = self
                .engine
                .store
                .reader()?
                .run_events_of(&r.id, &["workflow_resumed"])?
                .len();
            rows.push((
                r.id.clone(),
                format!(
                    "{}:{resumes}",
                    if terminal { "terminal" } else { "started" }
                ),
            ))
        }
        table.push_str(&change);
        self.publish(sub, STATUS, &table, rows, report).await?;
        for a in asks.iter().filter(|a| a.closed.is_none()) {
            let marker = format!("<!-- foundry-item-ask: {} -->", a.id);
            self.publish(
                sub,
                &marker,
                &ask_body(a, &marker),
                vec![(a.run_id.clone(), a.attention_ref())],
                report,
            )
            .await?;
        }
        if !live
            && !asks.iter().any(|a| a.closed.is_none())
            && !self
                .engine
                .store
                .reader()?
                .item_starts(&item.id)?
                .iter()
                .any(|s| s.status.is_waiting())
            && let Some(r) = runs
                .iter()
                .max_by_key(|r| (r.completed_at.as_ref().unwrap_or(&r.started_at), r.seq))
        {
            let marker = format!("<!-- foundry-item-result: {} -->", r.id);
            let outcome = r
                .outcome
                .as_ref()
                .map_or_else(String::new, |o| format!(" with outcome `{}`", line(o)));
            let body = format!(
                "{marker}\n**Foundry** finished its work on this item: the `{}` stage {}{outcome}.\n{change}",
                r.workflow,
                r.status.as_str()
            );
            self.publish(
                sub,
                &marker,
                &body,
                vec![(r.id.clone(), "result".into())],
                report,
            )
            .await?
        }
        Ok(())
    }
    pub(super) async fn echo(
        &self,
        sub: &SubjectRef,
        a: &Ask,
        closed: &AskClosure,
        report: &mut Report,
    ) -> Result<()> {
        let AskClosure::Answered { answer, act } = closed else {
            return Ok(());
        };
        if sub.kind != SubjectKind::Issue
            || matches!(&act.by,Some(db::Actor::Declared(b)) if b=="forge-sync"||b=="github-issue")
        {
            return Ok(());
        }
        let via = match act.via.as_str() {
            "slack" => "Slack",
            "api" | "web" => "the Foundry console",
            "manage_run" | "attention_tool" => "the chat",
            "cli" => "the command line",
            _ => "Foundry",
        };
        let chosen = match string(&answer["decision"]) {
            "" | "other" => String::new(),
            c => format!(": `{c}`"),
        };
        let marker = format!("<!-- factory-answer: {} -->", a.attention_ref());
        let mut body = format!("**Answer given in {via}**{chosen}\n\n");
        if let Some(text) = answer["text"].as_str().filter(|s| !s.is_empty()) {
            body.push_str(text);
            body.push_str("\n\n")
        }
        body.push_str(&marker);
        let key = format!("echo:{}", a.id);
        if self.seen(&key)? {
            return Ok(());
        }
        let Ok((comments, _)) =
            poll_comments(&self.forge, &sub.item, &CommentCursor::default()).await
        else {
            report.errors += 1;
            return Ok(());
        };
        if !comments
            .iter()
            .any(|c| self.owner(c) && c.body.contains(&marker))
        {
            if self.forge.comment_post(&sub.item, &body).await.is_err() {
                report.errors += 1;
                return Ok(());
            }
            report.comments += 1;
        }
        self.mark(&key)
    }
}
