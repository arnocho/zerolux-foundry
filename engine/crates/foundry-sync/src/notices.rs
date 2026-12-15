use super::*;
use std::time::Duration;

/// An outbound-only Slack destination. Credentials never enter the database.
pub struct Slack {
    client: reqwest::Client,
    credential: String,
    channel: String,
}
impl Slack {
    pub fn new(credential: String, channel: String) -> std::result::Result<Self, reqwest::Error> {
        Ok(Self {
            client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(30))
                .build()?,
            credential,
            channel,
        })
    }
    async fn post(&self, text: String, image: Option<String>) -> bool {
        let mut payload =
            json!({"channel":self.channel,"text":text,"unfurl_links":false,"unfurl_media":false});
        if let Some(url) = image {
            payload["blocks"] = json!([{"type":"section","text":{"type":"mrkdwn","text":text}},{"type":"image","image_url":url,"alt_text":"Product check"}])
        }
        let Ok(res) = self
            .client
            .post("https://slack.com/api/chat.postMessage")
            .bearer_auth(&self.credential)
            .json(&payload)
            .send()
            .await
        else {
            return false;
        };
        res.status().is_success() && res.json::<Value>().await.is_ok_and(|v| v["ok"] == true)
    }
}
fn plain(s: &str, n: usize) -> String {
    let mut line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > n {
        line = line.chars().take(n).collect();
        if let Some((before, _)) = line.rsplit_once(' ') {
            line = before.trim_end_matches([',', ';', ':', '.']).into()
        }
        line.push('…')
    }
    line.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
fn picture(repo: &str, body: &str) -> Option<String> {
    if !body.trim_start().starts_with("<!-- factory:seen -->") {
        return None;
    }
    let (_, image) = body.split_once("![")?;
    let (_, link) = image.split_once(&format!("](https://github.com/{repo}/blob/"))?;
    let (path, _) = link.split_once("?raw=true)")?;
    let (oid, file) = path.split_once('/')?;
    let (digest, ext) = file.split_once('.')?;
    let hex = |s: &str| {
        s.bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    };
    if !matches!(ext, "png" | "jpeg" | "jpg" | "gif" | "webp")
        || oid.len() != 40
        || digest.len() != 64
        || !hex(oid)
        || !hex(digest)
    {
        return None;
    }
    Some(format!("https://raw.githubusercontent.com/{repo}/{path}"))
}
fn quiet(v: &Value) -> bool {
    let stopped = &v["stoppedIn"];
    v["kind"] == "stopped"
        && v["failed"].is_null()
        && matches!(
            stage(string(&stopped["workflow"])),
            "close" | "discoveries" | "landed"
        )
        && matches!(
            string(&stopped["outcome"]),
            "" | "none" | "reshape" | "dropped"
        )
}
impl Syncer {
    fn due(&self, key: &str) -> Result<bool> {
        Ok(self.slack.is_some()
            && !self.seen(&format!("sent:{key}"))?
            && !self.recent(&format!("tried:{key}"))?)
    }
    pub(super) async fn tell(
        &self,
        key: &str,
        text: String,
        image: Option<String>,
        report: &mut Report,
    ) -> Result<()> {
        if let Some(slack) = &self.slack
            && self.due(key)?
        {
            self.mark(&format!("tried:{key}"))?;
            if slack.post(text, image).await {
                self.mark(&format!("sent:{key}"))?;
                report.notices += 1
            } else {
                report.errors += 1
            }
        }
        Ok(())
    }
    pub(super) async fn landed(
        &self,
        sub: &SubjectRef,
        run: &Run,
        report: &mut Report,
    ) -> Result<()> {
        let key = format!("land:{}", run.id);
        if !self.due(&key)? {
            return Ok(());
        }
        let repo = &sub.item.repo;
        let mut image = None;
        let mut text = "A change is merged.".to_string();
        let change = string(&run.inputs["change"]);
        if let Some(pr) = pull(repo, change) {
            let title = self
                .forge
                .pr_status(&pr)
                .await
                .map(|p| plain(&p.title, 80))
                .unwrap_or_default();
            text = format!(
                "*<{change}|{}#{} {title}>* is merged.",
                plain(&repo.path, 100),
                pr.number
            );
            if self
                .forge
                .repo_facts(repo)
                .await
                .is_ok_and(|r| r.visibility.eq_ignore_ascii_case("public"))
                && let Ok((comments, _)) =
                    poll_comments(&self.forge, &pr, &CommentCursor::default()).await
            {
                image = comments
                    .iter()
                    .filter(|c| self.owner(c))
                    .find_map(|c| picture(&repo.path, &c.body))
            }
        }
        if let Some(s) = run
            .result
            .as_ref()
            .and_then(|v| v.pointer("/returns/value/summary"))
            .and_then(Value::as_str)
        {
            text.push('\n');
            text.push_str(&plain(s, 200))
        }
        self.tell(&key, text, image, report).await
    }
    pub(super) async fn attention(&self, p: &Installation, report: &mut Report) -> Result<()> {
        let view = self.engine.store.reader()?.attention(Some(&p.project.id))?;
        let repo = RepoRef::new(&p.wiring.project.host, &p.wiring.project.path);
        for v in view["items"].as_array().into_iter().flatten() {
            let key = string(&v["ref"]);
            if key.is_empty() || quiet(v) || !self.due(key)? {
                continue;
            }
            let mut name = plain(&repo.path, 100);
            if let Some(sub) = subject(&repo, string(&v["item"]["key"])) {
                let title = self
                    .forge
                    .workitem_view(&sub.item)
                    .await
                    .map(|i| plain(&i.title, 80))
                    .unwrap_or_default();
                name = format!(
                    "<https://github.com/{}/issues/{}|{name}#{} {title}>",
                    repo.path, sub.item.number, sub.item.number
                )
            }
            let mut text = match string(&v["kind"]) {
                "owner_lost" => format!("*{name}* was interrupted. Resume the run in Foundry."),
                "refused_start" => format!(
                    "*{name}* could not start. {}",
                    plain(string(&v["reason"]), 200)
                ),
                "usage_limit" => {
                    format!("*{name}* waits until {}.", plain(string(&v["resetAt"]), 80))
                }
                "stopped" => format!(
                    "*{name}* stopped after {}. {}",
                    plain(stage(string(&v["stoppedIn"]["workflow"])), 80),
                    plain(
                        v["failed"]["error"]
                            .as_str()
                            .unwrap_or(string(&v["summary"])),
                        200
                    )
                ),
                _ => {
                    let Some(id) = key.strip_prefix("ask:") else {
                        continue;
                    };
                    let Some(a) = self
                        .engine
                        .store
                        .reader()?
                        .ask(id)?
                        .filter(|a| a.closed.is_none())
                    else {
                        continue;
                    };
                    let mut msg = format!("*{name}* {}", plain(&a.question, 200));
                    if matches!(stage(&a.workflow), "landgate" | "land")
                        && let Some(r) = self.engine.store.reader()?.run(&a.run_id)?
                        && let Some(pr) = pull(&repo, string(&r.inputs["change"]))
                    {
                        msg.push_str(&format!(
                            "\n<https://github.com/{}/pull/{}|Review the change>",
                            repo.path, pr.number
                        ))
                    }
                    if let Some((_, questions)) = a.context.split_once(HEADING) {
                        let lines = questions
                            .lines()
                            .map(|l| l.trim().trim_start_matches(['-', '•', '*', ' ']))
                            .filter(|l| !l.is_empty())
                            .collect::<Vec<_>>();
                        for l in lines.iter().take(5) {
                            msg.push_str(&format!("\n• {}", plain(l, 200)))
                        }
                        if lines.len() > 5 {
                            msg.push_str(&format!("\n• and {} more", lines.len() - 5))
                        }
                    }
                    if let Some(rec) = a.recommendation {
                        msg.push_str(&format!(
                            "\nRecommended: {}. {}",
                            plain(&rec.option, 60),
                            plain(&rec.why, 200)
                        ))
                    }
                    msg
                }
            };
            text.push_str(&format!(
                "\n<http://127.0.0.1:3200/console/p/{}/needs-you|See it in Foundry>",
                p.project.id
            ));
            self.tell(key, text, None, report).await?
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn image_is_pinned_to_same_repo() {
        let body = format!(
            "<!-- factory:seen -->\n![shot](https://github.com/a/b/blob/{}/{}.png?raw=true)",
            "a".repeat(40),
            "b".repeat(64)
        );
        assert!(picture("a/b", &body).is_some());
        assert!(picture("x/y", &body).is_none());
        assert!(picture("a/b", &body.replace(".png", "/../x.png")).is_none());
    }
    #[test]
    fn slack_escapes_mentions() {
        assert_eq!(
            plain("<!here> & <url>", 200),
            "&lt;!here&gt; &amp; &lt;url&gt;"
        )
    }
    #[test]
    fn failures_are_never_quiet() {
        let mut v =
            json!({"kind":"stopped","stoppedIn":{"workflow":"p:close","outcome":"dropped"}});
        assert!(quiet(&v));
        v["failed"] = json!({"error":"broken"});
        assert!(!quiet(&v))
    }
}
