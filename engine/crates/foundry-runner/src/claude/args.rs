use crate::claude::{ClaudeConfig, ClaudeRequest, PromptDelivery, SystemPrompt};

/// A tool a workflow node never gets: it hands work to a later wake-up of an interactive
/// session, and a node's turn ends with its process (`INTERACTIVE_ONLY_TOOLS` in
/// `node-config.ts`).
const INTERACTIVE_ONLY_TOOLS: [&str; 1] = ["ScheduleWakeup"];

/// Above this many bytes a prompt goes to stdin under [`PromptDelivery::Auto`]: Linux
/// refuses a single argument longer than 128 KiB.
const PROMPT_ARGUMENT_MAX_BYTES: usize = 96 * 1024;

/// True when the prompt of `request` travels as an argument, false when on stdin.
pub(crate) fn prompt_as_argument(config: &ClaudeConfig, request: &ClaudeRequest) -> bool {
    match config.prompt_delivery {
        PromptDelivery::Argument => true,
        PromptDelivery::Stdin => false,
        PromptDelivery::Auto => request.prompt.len() <= PROMPT_ARGUMENT_MAX_BYTES,
    }
}

/// The arguments of the `claude` binary for one turn.
pub(crate) fn build_args(config: &ClaudeConfig, request: &ClaudeRequest) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    let mut flag = |name: &str, value: Option<String>| {
        args.push(name.to_owned());
        if let Some(value) = value {
            args.push(value);
        }
    };

    // Non-interactive: one prompt, one result, then exit. The prompt follows `-p` at once:
    // several later flags take a list and would swallow a positional that came after them.
    flag(
        "-p",
        prompt_as_argument(config, request).then(|| request.prompt.clone()),
    );
    // Every event as one JSON line; the CLI requires `--verbose` for it in print mode.
    flag("--output-format", Some("stream-json".to_owned()));
    flag("--verbose", None);
    if config.scope.hook_events {
        flag("--include-hook-events", None);
    }
    if let Some(model) = request.model.as_ref().or(config.default_model.as_ref()) {
        flag("--model", Some(model.clone()));
    }
    // A node has no one to ask: every tool call is allowed, as under Legacy
    // (`permissionMode: 'bypassPermissions'`, `allowDangerouslySkipPermissions: true`).
    flag("--permission-mode", Some("bypassPermissions".to_owned()));
    flag("--setting-sources", Some(config.setting_sources.join(",")));
    match &request.system_prompt {
        None => {}
        Some(SystemPrompt::Append(text)) => flag("--append-system-prompt", Some(text.clone())),
        Some(SystemPrompt::Replace(text)) => flag("--system-prompt", Some(text.clone())),
    }
    if config.scope.per_request_system_prompt {
        // A recorded system prompt is re-sent verbatim when a session is resumed; a node
        // that resumes or forks another node's session brings its own.
        flag("--system-prompt-snapshot", Some("off".to_owned()));
    }
    if let Some(schema) = &request.output_schema {
        flag("--json-schema", Some(schema.to_json_text()));
    }
    if let Some(resume) = &request.resume {
        flag("--resume", Some(resume.session_id.clone()));
        if resume.fork {
            flag("--fork-session", None);
        }
    }
    if let Some(allowed) = &request.allowed_tools {
        // `allowed_tools` is the whole built-in tool set of the node; an empty list means
        // none (`--tools ""`).
        flag("--tools", Some(allowed.join(",")));
    }
    let mut denied: Vec<&str> = INTERACTIVE_ONLY_TOOLS.to_vec();
    for tool in &request.denied_tools {
        if !denied.contains(&tool.as_str()) {
            denied.push(tool);
        }
    }
    flag("--disallowedTools", Some(denied.join(",")));
    if config.scope.no_ambient_skills {
        flag("--disable-slash-commands", None);
    }
    if let Some(path) = &request.mcp_config {
        flag("--mcp-config", Some(path.to_string_lossy().into_owned()));
    }
    if config.scope.strict_mcp_config {
        flag("--strict-mcp-config", None);
    }
    if let Some(budget) = request.max_budget_usd {
        flag(
            "--max-budget-usd",
            Some(crate::value::js_float_text(budget)),
        );
    }
    if let Some(model) = &request.fallback_model {
        flag("--fallback-model", Some(model.clone()));
    }
    if let Some(effort) = &request.effort {
        flag("--effort", Some(effort.clone()));
    }
    if !request.betas.is_empty() {
        flag("--betas", Some(request.betas.join(",")));
    }
    if let Some(agents) = &request.agents {
        flag("--agents", Some(agents.to_json_text()));
    }
    if let Some(settings) = &request.settings {
        flag("--settings", Some(settings.to_json_text()));
    }
    args.extend(config.extra_args.iter().cloned());
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::claude::Resume;
    use crate::value::Json;

    fn request() -> ClaudeRequest {
        ClaudeRequest::new("Do the work.", "/work/item", Default::default())
    }

    #[test]
    fn a_plain_node_gets_the_workflow_scope() {
        let args = build_args(&ClaudeConfig::new("/opt/claude"), &request());
        assert_eq!(
            args,
            [
                "-p",
                "Do the work.",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-hook-events",
                "--permission-mode",
                "bypassPermissions",
                "--setting-sources",
                "project,user",
                "--system-prompt-snapshot",
                "off",
                "--disallowedTools",
                "ScheduleWakeup",
                "--disable-slash-commands",
                "--strict-mcp-config",
            ]
        );
    }

    #[test]
    fn every_option_maps_to_its_flag() {
        let mut config = ClaudeConfig::new("/opt/claude");
        config.default_model = Some("sonnet".to_owned());
        config.prompt_delivery = PromptDelivery::Stdin;
        config.extra_args = vec!["--debug".to_owned()];
        let mut request = request();
        request.model = Some("opus".to_owned());
        request.effort = Some("high".to_owned());
        request.output_schema = Json::parse(r#"{"type":"object","required":["b","a"]}"#).ok();
        request.resume = Some(Resume {
            session_id: "s-9".to_owned(),
            fork: true,
        });
        request.allowed_tools = Some(vec!["Read".to_owned(), "Grep".to_owned()]);
        request.denied_tools = vec!["WebFetch".to_owned(), "ScheduleWakeup".to_owned()];
        request.system_prompt = Some(SystemPrompt::Append("Be brief.".to_owned()));
        request.mcp_config = Some("/cfg/mcp.json".into());
        request.max_budget_usd = Some(2.5);
        request.fallback_model = Some("haiku".to_owned());
        request.betas = vec!["b1".to_owned(), "b2".to_owned()];
        let args = build_args(&config, &request);
        let has = |flag: &str, value: &str| {
            args.windows(2)
                .any(|pair| pair[0] == flag && pair[1] == value)
        };
        assert_eq!(
            args[..2],
            ["-p", "--output-format"],
            "the prompt is on stdin"
        );
        assert!(has("--model", "opus"));
        assert!(has("--effort", "high"));
        assert!(has(
            "--json-schema",
            r#"{"type":"object","required":["b","a"]}"#
        ));
        assert!(has("--resume", "s-9") && args.contains(&"--fork-session".to_owned()));
        assert!(has("--tools", "Read,Grep"));
        assert!(has("--disallowedTools", "ScheduleWakeup,WebFetch"));
        assert!(has("--append-system-prompt", "Be brief."));
        assert!(has("--mcp-config", "/cfg/mcp.json"));
        assert!(has("--max-budget-usd", "2.5"));
        assert!(has("--fallback-model", "haiku"));
        assert!(has("--betas", "b1,b2"));
        assert_eq!(args.last().map(String::as_str), Some("--debug"));
    }

    #[test]
    fn an_empty_tool_list_disables_every_tool_and_the_default_model_applies() {
        let mut config = ClaudeConfig::new("/opt/claude");
        config.default_model = Some("sonnet".to_owned());
        let mut request = request();
        request.allowed_tools = Some(Vec::new());
        let args = build_args(&config, &request);
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--tools" && pair[1].is_empty())
        );
        assert!(
            args.windows(2)
                .any(|pair| pair[0] == "--model" && pair[1] == "sonnet")
        );
    }

    #[test]
    fn a_long_prompt_goes_to_stdin_by_itself() {
        let config = ClaudeConfig::new("/opt/claude");
        let mut request = request();
        assert!(prompt_as_argument(&config, &request));
        request.prompt = "x".repeat(PROMPT_ARGUMENT_MAX_BYTES + 1);
        assert!(!prompt_as_argument(&config, &request));
        assert_eq!(
            build_args(&config, &request)[..2],
            ["-p", "--output-format"]
        );
    }
}
