//! Codex CLI JSONL adapter for the common command supervision loop.
//! Preserve the console's stream vocabulary. Never record raw command output or reasoning.
use super::{
    ClaudeEvent, ClaudeRequest, ProcessSpec, SystemPrompt, TokenUsage, TurnResult, stream::Turn,
};
use crate::{FailureClass, Json, ProviderFailure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

#[derive(Default)]
pub(super) struct Adapter {
    schema: Option<PathBuf>,
    final_message: Option<String>,
    pub stale: bool,
}
impl Drop for Adapter {
    fn drop(&mut self) {
        if let Some(path) = &self.schema {
            let _ = fs::remove_file(path);
        }
    }
}

fn config(message: &str) -> ProviderFailure {
    ProviderFailure::new(FailureClass::Misconfigured, message)
}

// Close objects recursively in a private copy. The pack's original schema
// remains the acceptance test after the provider returns.
fn close(schema: &mut Value) -> Result<(), ProviderFailure> {
    let Some(obj) = schema.as_object_mut() else {
        return Ok(());
    };
    if [
        "if",
        "then",
        "else",
        "allOf",
        "not",
        "dependentSchemas",
        "dependentRequired",
        "contains",
        "unevaluatedItems",
    ]
    .iter()
    .any(|key| obj.contains_key(*key))
    {
        return Err(config("Codex cannot safely constrain this schema"));
    }
    if obj.get("type").and_then(Value::as_str) == Some("object") || obj.contains_key("properties") {
        if let Some(required) = obj.get("required").and_then(Value::as_array)
            && required.iter().any(|key| {
                key.as_str()
                    .is_none_or(|k| obj.get("properties").and_then(|p| p.get(k)).is_none())
            })
        {
            return Err(config("Codex output requires an undeclared field"));
        }
        obj.insert("additionalProperties".into(), false.into());
    }
    for key in ["properties", "definitions", "$defs"] {
        if let Some(fields) = obj.get_mut(key).and_then(Value::as_object_mut) {
            for field in fields.values_mut() {
                close(field)?;
            }
        }
    }
    if let Some(items) = obj.get_mut("items") {
        close(items)?;
    }
    for key in ["anyOf", "oneOf", "prefixItems"] {
        if let Some(items) = obj.get_mut(key).and_then(Value::as_array_mut) {
            for item in items {
                close(item)?;
            }
        }
    }
    Ok(())
}

impl Adapter {
    pub fn prepare(
        &mut self,
        binary: &Path,
        r: &ClaudeRequest,
    ) -> Result<ProcessSpec, ProviderFailure> {
        if r.allowed_tools.is_some()
            || !r.denied_tools.is_empty()
            || r.max_budget_usd.is_some()
            || r.mcp_config.is_some()
            || r.settings.is_some()
            || r.agents.is_some()
            || r.fallback_model.is_some()
            || !r.betas.is_empty()
        {
            return Err(config(
                "Codex cannot enforce these provider-specific tool, budget or configuration options",
            ));
        }
        let model = r
            .model
            .as_deref()
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
            .ok_or_else(|| config("Missing Codex model"))?;
        let mut env = r.env.clone();
        env.retain(|name, _| !name.starts_with("CLAUDE_") && !name.starts_with("ANTHROPIC_"));
        // Only the operator's dedicated, unprivileged container supplies the outer sandbox.
        let outer = env.remove("FOUNDRY_CODEX_CONTAINER").as_deref() == Some("1");
        if outer && (!Path::new("/.dockerenv").exists() || nix::unistd::Uid::effective().is_root())
        {
            return Err(config(
                "Codex container mode requires a non-root Docker service",
            ));
        }
        let sandbox = if outer {
            "danger-full-access"
        } else {
            "workspace-write"
        };
        let mut args: Vec<String> = [
            "exec",
            "--ignore-user-config",
            "--ignore-rules",
            "--json",
            "--color",
            "never",
            "--disable",
            "multi_agent",
            "--sandbox",
            sandbox,
            "--model",
            model,
            "-c",
            "shell_environment_policy.inherit=\"all\"",
            "-c",
            "shell_environment_policy.ignore_default_excludes=true",
            "-c",
            "web_search=\"disabled\"",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        if let Some(effort) = &r.effort {
            if !matches!(
                effort.as_str(),
                "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
            ) {
                return Err(config("Unsupported Codex reasoning effort"));
            }
            args.extend(["-c".into(), format!("model_reasoning_effort=\"{effort}\"")]);
        }
        if let Some(schema) = &r.output_schema {
            let mut value = schema.to_value();
            close(&mut value)?;
            let path =
                std::env::temp_dir().join(format!("foundry-schema-{}.json", uuid::Uuid::new_v4()));
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .map_err(|_| config("Cannot create Codex schema file"))?;
            self.schema = Some(path.clone());
            f.write_all(value.to_string().as_bytes())
                .map_err(|_| config("Cannot write Codex schema"))?;
            args.extend(["--output-schema".into(), path.display().to_string()]);
        }
        if let Some(session) = &r.resume {
            if uuid::Uuid::parse_str(&session.session_id).is_err() {
                return Err(config("Invalid Codex thread id"));
            }
            args.push(if session.fork { "fork" } else { "resume" }.into());
            args.push(session.session_id.clone());
        }
        args.push("-".into());
        let prompt = match &r.system_prompt {
            Some(SystemPrompt::Append(s) | SystemPrompt::Replace(s)) => {
                format!("{s}\n\n---\n\n{}", r.prompt)
            }
            None => r.prompt.clone(),
        };
        Ok(ProcessSpec {
            program: binary.into(),
            args,
            cwd: r.cwd.clone(),
            env,
            stdin: Some(prompt.into_bytes()),
        })
    }

    pub fn accept(
        &mut self,
        line: &str,
        r: &ClaudeRequest,
        turn: &mut Turn,
    ) -> Option<(String, Vec<ClaudeEvent>)> {
        if turn.result.is_some() {
            return None;
        }
        let msg: Value = serde_json::from_str(line).ok()?;
        let kind = msg["type"].as_str()?;
        let item = &msg["item"];
        let record=match kind {
            "thread.started"=>{
                let id=msg["thread_id"].as_str()?;
                uuid::Uuid::parse_str(id).ok()?;
                json!({"type":"system","subtype":"init","provider":"codex","session_id":id,"model":r.model,"effort":r.effort})
            }
            "turn.started"=>json!({"type":"system","subtype":"turn_started","provider":"codex"}),
            "item.completed" if item["type"]=="agent_message"=>{
                let text=item["text"].as_str()?;
                if !matches!(item["phase"].as_str(),Some("commentary")){
                    self.final_message=Some(text.to_owned());
                }
                json!({"type":"assistant","provider":"codex","message":{"model":r.model,"content":[{"type":"text","text":text}]}})
            }
            "item.started" | "item.completed" if matches!(item["type"].as_str(),Some("command_execution"|"file_change"|"mcp_tool_call"|"web_search"))=>{
                let name=item["type"].as_str()?;
                let id=item["id"].as_str()?;
                if kind=="item.started" {
                    json!({"type":"assistant","provider":"codex","message":{"content":[{"type":"tool_use","id":id,"name":name,"input":{}}]}})
                } else {
                    json!({"type":"user","provider":"codex","message":{"content":[{"type":"tool_result","tool_use_id":id,"is_error":item["status"]=="failed" || item["exit_code"].as_i64().is_some_and(|x|x!=0)}]}})
                }
            }
            "turn.completed" | "turn.failed"=>{
                let usage=&msg["usage"];
                let tokens=usage["input_tokens"].as_u64().zip(usage["output_tokens"].as_u64()).map(|(input,output)|TokenUsage{
                    input,output,cache_read:usage["cached_input_tokens"].as_u64(),cache_write:None,total:input.checked_add(output),
                });
                let mut failure=None;
                if kind=="turn.failed" {
                    let err=&msg["error"];
                    let code=err["code"].as_str().or_else(||err["codexErrorInfo"].as_str()).unwrap_or_default();
                    self.stale=matches!(code,"thread_not_found"|"threadNotFound") && r.resume.is_some();
                    let class=match code {
                        "usageLimitExceeded"|"usage_limit_reached"=>FailureClass::QuotaExhausted,
                        "rateLimitExceeded"|"rate_limit_exceeded"=>FailureClass::RateLimited,
                        "unauthorized"|"invalid_api_key"=>FailureClass::Auth,
                        "serverOverloaded"=>FailureClass::Overloaded,
                        "modelNotFound"|"invalid_json_schema"=>FailureClass::Misconfigured,
                        "internalServerError"|"flexUnavailable"=>FailureClass::Transient,
                        "sessionBudgetExceeded"=>FailureClass::BudgetExceeded,
                        _=>FailureClass::Unknown
                    };
                    let mut f=ProviderFailure::new(class,&format!("Codex turn failed ({})",class.as_str()));
                    f.reset_at=err["resets_at"].as_i64().and_then(|at|crate::clock::iso_from_unix_millis(i128::from(at)*1000));
                    f.retry_after_ms=err["retry_after_ms"].as_u64();
                    failure=Some(f);
                } else if turn.session_id.is_none() {
                    failure=Some(ProviderFailure::new(FailureClass::Unknown,"Codex returned no valid thread id"));
                }
                let text=self.final_message.take().unwrap_or_default();
                let structured_output=r.output_schema.as_ref().and_then(|_|Json::parse(&text).ok());
                let message=json!({"type":"result","provider":"codex","session_id":turn.session_id,
                    "subtype":if failure.is_some(){"error_during_execution"}else{"success"},
                    "is_error":failure.is_some(),"result":text,"usage":tokens,
                    "structured_output":structured_output.as_ref().map(Json::to_value)});
                let result=TurnResult{session_id:turn.session_id.clone(),text:Some(text),structured_output,
                    failure,tokens,num_turns:Some(1),resolved_model:r.model.clone(),..Default::default()};
                turn.result=Some(result.clone());
                return Some((message.to_string(),vec![ClaudeEvent::Result(Box::new(result))]));
            }
            // The CLI may emit retry diagnostics before a successful completion.
            _=>return None,
        }.to_string();
        let events = turn.accept(&record);
        Some((record, events))
    }
}
