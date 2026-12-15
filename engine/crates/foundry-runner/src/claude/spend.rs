use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::value::Json;

/// Tokens of one turn. `input` counts fresh, cache-read and cache-write input tokens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    /// Input tokens, cache reads and cache writes included.
    pub input: u64,
    /// Output tokens.
    pub output: u64,
    /// Input tokens read from the cache, when reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    /// Input tokens written to the cache, when reported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    /// The provider's own total, when it reports one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
}

impl TokenUsage {
    /// The sum of two usages; a part only one side reports is kept from that side.
    pub fn plus(self, other: TokenUsage) -> TokenUsage {
        let add = |left: Option<u64>, right: Option<u64>| match (left, right) {
            (None, None) => None,
            (left, right) => Some(left.unwrap_or(0) + right.unwrap_or(0)),
        };
        TokenUsage {
            input: self.input + other.input,
            output: self.output + other.output,
            cache_read: add(self.cache_read, other.cache_read),
            cache_write: add(self.cache_write, other.cache_write),
            total: add(self.total, other.total),
        }
    }
}

/// One model's cumulative token counts, as JavaScript numbers: a missing count is NaN, as
/// `undefined - 0` is in the reference.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ModelTokens {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

impl ModelTokens {
    pub(crate) fn from_json(usage: &Json) -> Self {
        let number = |key: &str| usage.get(key).and_then(Json::as_f64).unwrap_or(f64::NAN);
        Self {
            input: number("inputTokens"),
            output: number("outputTokens"),
            cache_read: number("cacheReadInputTokens"),
            cache_write: number("cacheCreationInputTokens"),
        }
    }
}

/// What a session had spent before this turn.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SpendBaseline {
    /// A new session: nothing to subtract.
    Fresh,
    /// The session's recorded totals.
    Known {
        cost_usd: f64,
        /// Per model: output tokens always, the other counts when recorded.
        model_usage: Vec<(String, BaselineTokens)>,
    },
    /// The session has a history that could not be read: this turn's share is unknown.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct BaselineTokens {
    pub output: f64,
    pub input: Option<f64>,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

/// One turn's share of a session's cumulative spend.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct QuerySpend {
    pub cost_usd: Option<f64>,
    /// The models that produced output in this turn, with their output tokens.
    pub models: Vec<(String, f64)>,
    pub tokens: Option<TokenUsage>,
}

fn delta(usage: &ModelTokens, previous: Option<&BaselineTokens>) -> ModelTokens {
    // A model the baseline knows but without a count: that count's share is unknown (NaN).
    let minus = |now: f64, before: Option<Option<f64>>| match before {
        None => now,
        Some(before) => now - before.unwrap_or(f64::NAN),
    };
    ModelTokens {
        input: minus(usage.input, previous.map(|p| p.input)),
        output: usage.output - previous.map_or(0.0, |p| p.output),
        cache_read: minus(usage.cache_read, previous.map(|p| p.cache_read)),
        cache_write: minus(usage.cache_write, previous.map(|p| p.cache_write)),
    }
}

fn tokens_since(
    baseline: &SpendBaseline,
    cumulative: &[(String, ModelTokens)],
) -> Option<TokenUsage> {
    let empty = Vec::new();
    let base = match baseline {
        SpendBaseline::Unknown => return None,
        SpendBaseline::Fresh => &empty,
        SpendBaseline::Known {
            cost_usd,
            model_usage,
        } => {
            if *cost_usd > 0.0 && model_usage.is_empty() {
                return None;
            }
            model_usage
        }
    };
    if base
        .iter()
        .any(|(model, _)| !cumulative.iter().any(|(name, _)| name == model))
    {
        return None;
    }
    let mut input = 0.0;
    let mut output = 0.0;
    let mut cache_read = 0.0;
    let mut cache_write = 0.0;
    for (model, usage) in cumulative {
        let previous = base
            .iter()
            .find(|(name, _)| name == model)
            .map(|(_, tokens)| tokens);
        let delta = delta(usage, previous);
        let parts = [
            delta.input,
            delta.output,
            delta.cache_read,
            delta.cache_write,
        ];
        if parts.iter().any(|value| !value.is_finite() || *value < 0.0) {
            return None;
        }
        input += delta.input + delta.cache_read + delta.cache_write;
        output += delta.output;
        cache_read += delta.cache_read;
        cache_write += delta.cache_write;
    }
    Some(TokenUsage {
        input: input as u64,
        output: output as u64,
        cache_read: Some(cache_read as u64),
        cache_write: Some(cache_write as u64),
        total: None,
    })
}

/// This turn's share of the cumulative `cost_usd` and per-model totals (`spendSince`).
pub(crate) fn spend_since(
    baseline: &SpendBaseline,
    cost_usd: Option<f64>,
    cumulative: &[(String, ModelTokens)],
) -> QuerySpend {
    let tokens = tokens_since(baseline, cumulative);
    match baseline {
        SpendBaseline::Fresh => QuerySpend {
            cost_usd,
            models: cumulative
                .iter()
                .map(|(model, usage)| (model.clone(), usage.output))
                .collect(),
            tokens,
        },
        SpendBaseline::Unknown => QuerySpend {
            cost_usd: None,
            models: if cumulative.len() == 1 {
                cumulative
                    .iter()
                    .map(|(model, usage)| (model.clone(), usage.output))
                    .collect()
            } else {
                Vec::new()
            },
            tokens,
        },
        SpendBaseline::Known {
            cost_usd: base_cost,
            model_usage,
        } => {
            let cost = cost_usd
                .map(|total| total - base_cost)
                .filter(|share| *share >= 0.0);
            let models = cumulative
                .iter()
                .filter_map(|(model, usage)| {
                    let before = model_usage
                        .iter()
                        .find(|(name, _)| name == model)
                        .map_or(0.0, |(_, t)| t.output);
                    let share = usage.output - before;
                    (share > 0.0).then(|| (model.clone(), share))
                })
                .collect();
            QuerySpend {
                cost_usd: cost,
                models,
                tokens,
            }
        }
    }
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36 && uuid::Uuid::try_parse(text).is_ok()
}

fn count(value: Option<&Json>) -> Option<Option<f64>> {
    match value {
        None => Some(None),
        Some(Json::Number(number)) => number
            .as_f64()
            .filter(|n| *n >= 0.0 && n.fract() == 0.0)
            .map(Some),
        Some(_) => None,
    }
}

/// The baseline a transcript records for `session_id`: its last `cost-state` line
/// (`parseSessionSpend`). Anything unreadable makes the baseline unknown.
pub(crate) fn parse_session_spend(transcript: &str, session_id: &str) -> SpendBaseline {
    let mut last: Option<Json> = None;
    for line in transcript.split('\n') {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(record) = Json::parse(line) else {
            return SpendBaseline::Unknown;
        };
        match record.get("type") {
            Some(Json::String(kind)) => {
                if kind == "cost-state" {
                    last = Some(record);
                }
            }
            _ => return SpendBaseline::Unknown,
        }
    }
    let Some(record) = last else {
        return SpendBaseline::Unknown;
    };
    if record.get("sessionId").and_then(Json::as_str) != Some(session_id) {
        return SpendBaseline::Unknown;
    }
    if !matches!(
        record.get("hasUnknownModelCost"),
        None | Some(Json::Bool(false))
    ) {
        return SpendBaseline::Unknown;
    }
    let Some(cost_usd) = record
        .get("totalCostUSD")
        .and_then(Json::as_f64)
        .filter(|cost| *cost >= 0.0)
    else {
        return SpendBaseline::Unknown;
    };
    let Some(usage) = record.get("modelUsage").and_then(Json::as_object) else {
        return SpendBaseline::Unknown;
    };
    let mut model_usage = Vec::with_capacity(usage.len());
    for (model, tokens) in usage {
        if tokens.as_object().is_none() {
            return SpendBaseline::Unknown;
        }
        let parts = (
            count(tokens.get("outputTokens")),
            count(tokens.get("inputTokens")),
            count(tokens.get("cacheReadInputTokens")),
            count(tokens.get("cacheCreationInputTokens")),
        );
        let (Some(Some(output)), Some(input), Some(cache_read), Some(cache_write)) = parts else {
            return SpendBaseline::Unknown;
        };
        model_usage.push((
            model.clone(),
            BaselineTokens {
                output,
                input,
                cache_read,
                cache_write,
            },
        ));
    }
    SpendBaseline::Known {
        cost_usd,
        model_usage,
    }
}

/// Every transcript file of `session_id` under the Claude configuration directory of a
/// step: `<CLAUDE_CONFIG_DIR or $HOME/.claude>/projects/<project>/<session>.jsonl`.
fn find_transcripts(
    session_id: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> std::io::Result<Vec<PathBuf>> {
    let config_dir = match env.get("CLAUDE_CONFIG_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(env.get("HOME").map(String::as_str).unwrap_or("/")).join(".claude"),
    };
    let projects = cwd.join(config_dir).join("projects");
    let mut matches = Vec::new();
    for entry in std::fs::read_dir(projects)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let path = entry.path().join(format!("{session_id}.jsonl"));
        match std::fs::metadata(&path) {
            Ok(_) => matches.push(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(matches)
}

/// The baseline of a turn: fresh without a session to resume, else what the session's
/// transcript records (`readSessionSpendBaseline`).
pub(crate) fn read_baseline(
    resume: Option<&str>,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> SpendBaseline {
    let Some(session_id) = resume else {
        return SpendBaseline::Fresh;
    };
    if !is_uuid(session_id) {
        return SpendBaseline::Unknown;
    }
    let Ok(paths) = find_transcripts(session_id, cwd, env) else {
        return SpendBaseline::Unknown;
    };
    let [path] = paths.as_slice() else {
        return SpendBaseline::Unknown;
    };
    match std::fs::read_to_string(path) {
        Ok(transcript) => parse_session_spend(&transcript, session_id),
        Err(_) => SpendBaseline::Unknown,
    }
}

/// Whether no transcript exists for `session_id`: `Some(true)` when it is certainly gone,
/// `None` when that cannot be told (`claudeSessionTranscriptMissing`).
pub(crate) fn transcript_missing(
    session_id: &str,
    cwd: &Path,
    env: &BTreeMap<String, String>,
) -> Option<bool> {
    if !is_uuid(session_id) {
        return None;
    }
    match find_transcripts(session_id, cwd, env) {
        Ok(paths) => Some(paths.is_empty()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(true),
        Err(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "6f1c2a34-5b6d-4e7f-8a9b-0c1d2e3f4a5b";

    fn tokens(input: f64, output: f64, cache_read: f64, cache_write: f64) -> ModelTokens {
        ModelTokens {
            input,
            output,
            cache_read,
            cache_write,
        }
    }

    #[test]
    fn a_fresh_session_reports_its_totals() {
        let spend = spend_since(
            &SpendBaseline::Fresh,
            Some(0.5),
            &[("opus".to_owned(), tokens(10.0, 20.0, 3.0, 4.0))],
        );
        assert_eq!(spend.cost_usd, Some(0.5));
        assert_eq!(
            spend.tokens,
            Some(TokenUsage {
                input: 17,
                output: 20,
                cache_read: Some(3),
                cache_write: Some(4),
                total: None
            })
        );
    }

    #[test]
    fn a_resumed_session_reports_only_its_share() {
        let baseline = SpendBaseline::Known {
            cost_usd: 0.25,
            model_usage: vec![(
                "opus".to_owned(),
                BaselineTokens {
                    output: 100.0,
                    input: Some(40.0),
                    cache_read: Some(10.0),
                    cache_write: Some(0.0),
                },
            )],
        };
        let cumulative = [
            ("opus".to_owned(), tokens(70.0, 160.0, 30.0, 5.0)),
            ("haiku".to_owned(), tokens(1.0, 2.0, 0.0, 0.0)),
        ];
        let spend = spend_since(&baseline, Some(0.75), &cumulative);
        assert_eq!(spend.cost_usd, Some(0.5));
        assert_eq!(
            spend.models,
            vec![("opus".to_owned(), 60.0), ("haiku".to_owned(), 2.0)]
        );
        assert_eq!(
            spend.tokens,
            Some(TokenUsage {
                input: 30 + 20 + 5 + 1,
                output: 62,
                cache_read: Some(20),
                cache_write: Some(5),
                total: None
            })
        );
    }

    #[test]
    fn an_unknown_or_inconsistent_baseline_gives_no_figures() {
        let cumulative = [("opus".to_owned(), tokens(70.0, 160.0, 30.0, 5.0))];
        let spend = spend_since(&SpendBaseline::Unknown, Some(0.75), &cumulative);
        assert_eq!((spend.cost_usd, spend.tokens), (None, None));
        // The cumulative cost fell below the baseline: the share cannot be negative.
        let baseline = SpendBaseline::Known {
            cost_usd: 1.0,
            model_usage: Vec::new(),
        };
        let spend = spend_since(&baseline, Some(0.75), &cumulative);
        assert_eq!((spend.cost_usd, spend.tokens), (None, None));
        // A model of the baseline is missing from the cumulative record.
        let baseline = SpendBaseline::Known {
            cost_usd: 0.1,
            model_usage: vec![(
                "sonnet".to_owned(),
                BaselineTokens {
                    output: 1.0,
                    input: None,
                    cache_read: None,
                    cache_write: None,
                },
            )],
        };
        assert_eq!(spend_since(&baseline, Some(0.75), &cumulative).tokens, None);
    }

    #[test]
    fn the_last_cost_state_line_is_the_baseline() {
        let transcript = format!(
            "{{\"type\":\"user\"}}\n{{\"type\":\"cost-state\",\"sessionId\":\"{SESSION}\",\"totalCostUSD\":0.1,\"modelUsage\":{{}}}}\n\n{{\"type\":\"cost-state\",\"sessionId\":\"{SESSION}\",\"totalCostUSD\":0.3,\"modelUsage\":{{\"opus\":{{\"outputTokens\":12,\"inputTokens\":4}}}}}}\n"
        );
        assert_eq!(
            parse_session_spend(&transcript, SESSION),
            SpendBaseline::Known {
                cost_usd: 0.3,
                model_usage: vec![(
                    "opus".to_owned(),
                    BaselineTokens {
                        output: 12.0,
                        input: Some(4.0),
                        cache_read: None,
                        cache_write: None
                    }
                )],
            }
        );
        assert_eq!(
            parse_session_spend("not json\n", SESSION),
            SpendBaseline::Unknown
        );
        assert_eq!(
            parse_session_spend("{\"type\":\"user\"}\n", SESSION),
            SpendBaseline::Unknown
        );
        assert_eq!(
            parse_session_spend(&transcript, "another-session"),
            SpendBaseline::Unknown
        );
    }

    #[test]
    fn transcripts_are_found_under_the_claude_home() {
        let home = std::env::temp_dir().join(format!("foundry-spend-{}", uuid::Uuid::new_v4()));
        let project = home.join(".claude").join("projects").join("-work-item");
        std::fs::create_dir_all(&project).unwrap_or_else(|error| panic!("{error}"));
        let mut env = BTreeMap::new();
        env.insert("HOME".to_owned(), home.to_string_lossy().into_owned());
        assert_eq!(
            transcript_missing(SESSION, Path::new("/"), &env),
            Some(true)
        );
        assert_eq!(
            read_baseline(Some(SESSION), Path::new("/"), &env),
            SpendBaseline::Unknown
        );
        let record = format!(
            "{{\"type\":\"cost-state\",\"sessionId\":\"{SESSION}\",\"totalCostUSD\":2,\"modelUsage\":{{}}}}\n"
        );
        std::fs::write(project.join(format!("{SESSION}.jsonl")), record)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            transcript_missing(SESSION, Path::new("/"), &env),
            Some(false)
        );
        assert_eq!(
            read_baseline(Some(SESSION), Path::new("/"), &env),
            SpendBaseline::Known {
                cost_usd: 2.0,
                model_usage: Vec::new()
            }
        );
        assert_eq!(
            read_baseline(None, Path::new("/"), &env),
            SpendBaseline::Fresh
        );
        assert_eq!(
            read_baseline(Some("not-a-uuid"), Path::new("/"), &env),
            SpendBaseline::Unknown
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
