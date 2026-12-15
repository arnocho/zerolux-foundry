use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::binding::parse_bindings;
use crate::error::LoadError;
use crate::expand;
use crate::model::{
    AskOption, Authored, Include, Input, MaxParallel, ModelRef, NamedScript, Node, NodeContext,
    NodeKind, Pack, Retry, RetryOn, Returns, Runtime, TriggerRule, Workflow,
};
use crate::read::{self, At};
use crate::settings::parse_settings;

const MANIFEST: &str = "foundry-plugin.json";
const DECLARATION: &str = ".pack/pack.yaml";

/// Node modes of Legacy this engine does not run.
const UNSUPPORTED_MODES: [&str; 6] = [
    "loop",
    "loop_group",
    "approval",
    "wait",
    "cancel",
    "workflow",
];
/// Node keys of Legacy this engine does not implement.
const UNSUPPORTED_NODE_KEYS: [&str; 18] = [
    "provider",
    "idle_timeout",
    "hooks",
    "mcp",
    "skills",
    "plugins",
    "agents",
    "tools",
    "pi",
    "effort",
    "betas",
    "sandbox",
    "always_run",
    "persist_session",
    "output_type",
    "deps",
    "timeout",
    "on_timeout",
];
const NODE_KEYS: [&str; 22] = [
    "id",
    "description",
    "display",
    "depends_on",
    "when",
    "trigger_rule",
    "model",
    "context",
    "output_format",
    "allowed_tools",
    "denied_tools",
    "needs",
    "retry",
    "mutates_checkout",
    "with",
    "command",
    "prompt",
    "bash",
    "script",
    "runtime",
    "include",
    "fan_out",
];
const WORKFLOW_KEYS: [&str; 8] = [
    "name",
    "description",
    "model",
    "inputs",
    "observes",
    "returns",
    "display",
    "nodes",
];

/// Loads the pack in `dir`.
///
/// The error names the file and, when one is at fault, the key. A workflow whose graph cannot
/// be built (a missing command file, an include that does not resolve, a cycle) still loads:
/// what is wrong is kept in its `problems` and reported by [`crate::check`], so one broken
/// stage does not hide the rest.
pub fn load(dir: impl AsRef<Path>) -> Result<Pack, LoadError> {
    let dir = dir.as_ref();
    let manifest = read_manifest(dir)?;
    let mut warnings = Vec::new();

    let declaration_file = Path::new(DECLARATION);
    let at = At::new(declaration_file, "");
    let declared = match read_text(dir, declaration_file) {
        Ok(text) => {
            let raw = crate::yaml::parse(&text)
                .map_err(|error| at.error(format!("not valid YAML: {error}")))?;
            match raw {
                Value::Null => Map::new(),
                Value::Object(map) => map,
                _ => return Err(at.error("must be a mapping with 'inputs:', 'bindings:'")),
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Map::new(),
        Err(error) => return Err(at.error(format!("could not be read: {error}"))),
    };
    if declared.contains_key("forge") {
        return Err(at
            .child("forge")
            .error("forge needs are not supported by this engine"));
    }
    if let Some(key) = read::unknown_key(&declared, &["inputs", "bindings"]) {
        return Err(at.child(key).error(format!(
            "unknown key '{key}'; this file holds only 'inputs:', 'bindings:'"
        )));
    }
    let section = |name: &str| -> Result<Option<&Map<String, Value>>, LoadError> {
        match declared.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::Object(map)) => Ok(Some(map)),
            Some(_) => Err(at.child(name).error(format!("'{name}' must be a mapping"))),
        }
    };
    let settings = parse_settings(section("inputs")?, &at.child("inputs"), &mut warnings)?;
    let bindings = parse_bindings(section("bindings")?, &at.child("bindings"))?;

    let mut pack = Pack {
        dir: dir.to_path_buf(),
        key: match &manifest.owner {
            Some(owner) => format!("{owner}.{}", manifest.name),
            None => manifest.name.clone(),
        },
        name: manifest.name,
        owner: manifest.owner,
        description: manifest.description,
        document: crate::document::load_document(dir, manifest.document.as_deref()),
        metric_views: crate::document::load_metric_views(dir),
        settings,
        bindings,
        workflows: Vec::new(),
        warnings,
    };
    let mut workflows = Vec::new();
    for (name, file) in &manifest.entrypoints {
        workflows.push(read_workflow(dir, &pack, name, Path::new(file))?);
    }
    for (_, file) in &manifest.entrypoints {
        collect_warnings(dir, Path::new(file), &mut pack.warnings);
    }
    pack.workflows = workflows;
    expand::expand_pack(&mut pack);
    Ok(pack)
}

fn read_text(dir: &Path, file: &Path) -> std::io::Result<String> {
    std::fs::read_to_string(dir.join(file))
}

struct Manifest {
    name: String,
    owner: Option<String>,
    description: String,
    document: Option<String>,
    entrypoints: Vec<(String, String)>,
}

/// Whether `text` matches `^[A-Za-z0-9_][A-Za-z0-9._-]*$`.
fn is_segment(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphanumeric() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn read_manifest(dir: &Path) -> Result<Manifest, LoadError> {
    let file = Path::new(MANIFEST);
    let at = At::new(file, "");
    let text =
        read_text(dir, file).map_err(|error| at.error(format!("could not be read: {error}")))?;
    let raw: Value = serde_json::from_str(&text)
        .map_err(|error| at.error(format!("not valid JSON: {error}")))?;
    let map = read::object(&raw, &at)?;
    let field = |name: &str| {
        map.get(name)
            .ok_or_else(|| at.child(name).error("is required"))
    };
    if field("schemaVersion")?.as_u64() != Some(1) {
        return Err(at.child("schemaVersion").error("must be 1"));
    }
    if field("kind")?.as_str() != Some("workflow-pack") {
        return Err(at
            .child("kind")
            .error("must be workflow-pack: this engine loads workflow packs only"));
    }
    let name = read::string(field("name")?, &at.child("name"))?;
    if !read::is_kebab(&name) {
        return Err(at.child("name").error("lowercase words joined by \"-\""));
    }
    let description = read::non_empty(field("description")?, &at.child("description"))?;
    let owner = read::get(map, "owner")
        .map(|v| read::string(v, &at.child("owner")))
        .transpose()?;
    if let Some(owner) = &owner {
        let valid = !owner.is_empty()
            && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !owner.starts_with('-')
            && !owner.ends_with('-');
        if !valid {
            return Err(at
                .child("owner")
                .error("must be a GitHub owner such as acme"));
        }
    }
    let document = read::get(map, "document")
        .map(|v| read::string(v, &at.child("document")))
        .transpose()?;
    if let Some(document) = &document {
        let inside = document.ends_with(".md")
            && document.split('/').all(|part| part != "..")
            && document
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            && document
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '/' | '-'));
        if !inside {
            return Err(at
                .child("document")
                .error("must be a .md file inside the pack"));
        }
    }
    let here = at.child("entrypoints");
    let mut entrypoints = Vec::new();
    for (workflow, path) in read::object(field("entrypoints")?, &here)? {
        let at = here.child(workflow);
        if !read::is_kebab(workflow) {
            return Err(at.error("lowercase words joined by \"-\""));
        }
        let path = read::string(path, &at)?;
        let shaped = match path.split_once('/') {
            Some((folder, file)) => {
                is_segment(folder)
                    && is_segment(file)
                    && (file.ends_with(".yaml") || file.ends_with(".yml"))
                    && !path.contains("..")
            }
            None => false,
        };
        if !shaped {
            return Err(at.error("must be <workflow folder>/<file>.yaml"));
        }
        if entrypoints.iter().any(|(_, other)| *other == path) {
            return Err(here.error("each entrypoint must name a different workflow file"));
        }
        entrypoints.push((workflow.clone(), path));
    }
    if entrypoints.is_empty() {
        return Err(here.error("must declare at least one entrypoint"));
    }
    Ok(Manifest {
        name,
        owner,
        description,
        document,
        entrypoints,
    })
}

fn parse_model(value: &Value, at: &At) -> Result<ModelRef, LoadError> {
    match value {
        Value::String(name) => Ok(ModelRef::Name(name.clone())),
        Value::Array(_) => {
            let refs = read::string_list(value, at)?;
            if refs.len() < 2 {
                return Err(at.error(
                    "a model preference list needs at least one @alias and a final tier or model",
                ));
            }
            let last = refs.len() - 1;
            for (index, entry) in refs.iter().enumerate() {
                if index == last && entry.starts_with('@') {
                    return Err(at.error(format!(
                        "the last entry of a model preference list must be a tier or a model id, not the alias '{entry}', so the list always resolves"
                    )));
                }
                if index != last && !entry.starts_with('@') {
                    return Err(at.error(format!(
                        "'{entry}' can only be the last entry of a model preference list; entries before it must be @aliases"
                    )));
                }
            }
            Ok(ModelRef::Preference(refs))
        }
        other => Err(at.error(format!(
            "must be a model name or a preference list, got {}",
            read::describe(other)
        ))),
    }
}

fn parse_inputs(value: &Value, at: &At, pack: &Pack) -> Result<Vec<Input>, LoadError> {
    let mut inputs = Vec::new();
    for (name, raw) in read::object(value, at)? {
        let here = at.child(name);
        if !read::is_input_name(name) {
            return Err(here.error(format!(
                "input '{name}' is not a valid name: start with a letter or underscore, then letters, digits, underscores or hyphens"
            )));
        }
        let empty = Map::new();
        let spec = if raw.is_null() {
            &empty
        } else {
            read::object(raw, &here)?
        };
        if spec.contains_key("at") {
            return Err(here
                .child("at")
                .error("'at: checkout' is not supported by this engine"));
        }
        read::only_keys(
            spec,
            &["description", "default", "required", "result_of"],
            &here,
        )?;
        inputs.push(Input {
            name: name.clone(),
            description: read::get(spec, "description")
                .map(|v| read::string(v, &here.child("description")))
                .transpose()?,
            default: spec.get("default").cloned(),
            required: read::get(spec, "required")
                .map(|v| read::boolean(v, &here.child("required")))
                .transpose()?
                == Some(true),
            result_of: read::get(spec, "result_of")
                .map(|v| read::non_empty(v, &here.child("result_of")))
                .transpose()?
                .map(|name| pack.qualify(&name)),
        });
    }
    let mut owners: Vec<(String, &str)> = Vec::new();
    for input in &inputs {
        let env = read::input_env_key(&input.name);
        if let Some((_, existing)) = owners.iter().find(|(key, _)| *key == env) {
            return Err(at.error(format!(
                "Inputs '{existing}' and '{}' both map to env var '{env}' — rename one so each input has a unique env key",
                input.name
            )));
        }
        owners.push((env, &input.name));
    }
    Ok(inputs)
}

fn parse_returns(value: &Value, at: &At) -> Result<Returns, LoadError> {
    let mut returns = Returns {
        node: String::new(),
        outcome: None,
        asks: None,
        waits: None,
        summary: None,
        ends: Vec::new(),
        options: None,
    };
    if let Value::String(node) = value {
        returns.node = node.clone();
        return Ok(returns);
    }
    let map = read::object(value, at)?;
    if map.contains_key("waits") {
        return Err(at
            .child("waits")
            .error("returns.waits is not supported by this engine"));
    }
    read::only_keys(
        map,
        &["node", "outcome", "summary", "ends", "asks", "options"],
        at,
    )?;
    let text = |name: &str| {
        read::get(map, name)
            .map(|v| read::non_empty(v, &at.child(name)))
            .transpose()
    };
    returns.outcome = text("outcome")?;
    returns.summary = text("summary")?;
    returns.asks = text("asks")?;
    returns.node = match text("node")? {
        Some(node) => node,
        None => {
            let key = ["outcome", "summary", "asks"]
                .into_iter()
                .find(|key| map.contains_key(*key))
                .unwrap_or("node");
            let field = map.get(key).and_then(Value::as_str).unwrap_or_default();
            return Err(at.child("node").error(format!(
                "Workflow declares returns.{key}: '{field}' without a returns node"
            )));
        }
    };
    if let Some(ends) = read::get(map, "ends") {
        returns.ends = read::string_list(ends, &at.child("ends"))?;
    }
    if let Some(options) = read::get(map, "options") {
        let here = at.child("options");
        let mut parsed: Vec<AskOption> = Vec::new();
        for (index, option) in read::list(options, &here)?.iter().enumerate() {
            let here = here.index(index);
            let map = read::object(option, &here)?;
            read::only_keys(map, &["id", "label", "does", "cost"], &here)?;
            let required = |name: &str| {
                map.get(name)
                    .ok_or_else(|| here.child(name).error("is required"))
                    .and_then(|v| read::non_empty(v, &here.child(name)))
            };
            let id = required("id")?;
            if !read::is_kebab(&id) {
                return Err(here
                    .child("id")
                    .error(format!("'{id}' is not an option id: kebab-case, one token")));
            }
            if id == "other" {
                return Err(here
                    .child("id")
                    .error("'other' is reserved: every ask offers it"));
            }
            if parsed.iter().any(|other| other.id == id) {
                return Err(here
                    .child("id")
                    .error(format!("'{id}' is declared more than once")));
            }
            let label = read::get(map, "label")
                .map(|v| read::string(v, &here.child("label")))
                .transpose()?;
            let label = label.map(|label| crate::json::js_trim(&label).to_string());
            if label
                .as_ref()
                .is_some_and(|label| label.is_empty() || label.encode_utf16().count() > 80)
            {
                return Err(here.child("label").error("must be 1 to 80 characters"));
            }
            parsed.push(AskOption {
                id,
                label,
                does: required("does")?,
                cost: required("cost")?,
            });
        }
        if parsed.len() < 2 {
            return Err(here.error("must declare at least two options"));
        }
        returns.options = Some(parsed);
    }
    Ok(returns)
}

fn parse_trigger_rule(value: &Value, at: &At) -> Result<TriggerRule, LoadError> {
    match read::string(value, at)?.as_str() {
        "all_success" => Ok(TriggerRule::AllSuccess),
        "one_success" => Ok(TriggerRule::OneSuccess),
        "none_failed_min_one_success" => Ok(TriggerRule::NoneFailedMinOneSuccess),
        "all_done" => Ok(TriggerRule::AllDone),
        other => Err(at.error(format!(
            "must be all_success, one_success, none_failed_min_one_success or all_done, got '{other}'"
        ))),
    }
}

fn parse_retry(value: &Value, at: &At) -> Result<Retry, LoadError> {
    let map = read::object(value, at)?;
    read::only_keys(map, &["max_attempts", "delay_ms", "on_error"], at)?;
    let attempts = map
        .get("max_attempts")
        .ok_or_else(|| at.child("max_attempts").error("is required"))?;
    let max_attempts = attempts
        .as_u64()
        .filter(|n| (1..=5).contains(n))
        .map(|n| n as u32);
    let max_attempts = max_attempts.ok_or_else(|| {
        at.child("max_attempts")
            .error("'retry.max_attempts' must be between 1 and 5")
    })?;
    let delay_ms = match read::get(map, "delay_ms") {
        None => None,
        Some(value) => Some(value.as_u64().filter(|ms| *ms <= 60_000).ok_or_else(|| {
            at.child("delay_ms")
                .error("'retry.delay_ms' must not exceed 60000")
        })?),
    };
    let on_error = match read::get(map, "on_error") {
        None => None,
        Some(value) => Some(match read::string(value, &at.child("on_error"))?.as_str() {
            "transient" => RetryOn::Transient,
            "schema_unmet" => RetryOn::SchemaUnmet,
            "all" => RetryOn::All,
            other => {
                return Err(at.child("on_error").error(format!(
                    "must be transient, schema_unmet or all, got '{other}'"
                )));
            }
        }),
    };
    Ok(Retry {
        max_attempts,
        delay_ms,
        on_error,
    })
}

/// A string with the surrounding whitespace removed, as the original node schema reads a body.
fn trimmed(value: &Value, at: &At) -> Result<String, LoadError> {
    read::string(value, at).map(|text| crate::json::js_trim(&text).to_string())
}

/// Whether a `script:` value is a body rather than the name of a script file
/// (`isInlineScript` in `executor-shared.ts`).
pub(crate) fn is_inline_script(script: &str) -> bool {
    script.contains('\n') || script.chars().any(|c| ";(){}&|<>$`\"' ".contains(c))
}

/// Finds a named script: the workflow's own `scripts/` folder first, then the pack's shared one.
fn find_script(dir: &Path, folder: &str, name: &str) -> Option<(PathBuf, Runtime)> {
    let roots = [
        PathBuf::from(folder).join("scripts"),
        PathBuf::from(".shared/scripts"),
    ];
    for root in roots {
        for (extension, runtime) in [
            ("ts", Runtime::Bun),
            ("js", Runtime::Bun),
            ("py", Runtime::Uv),
        ] {
            let path = root.join(format!("{name}.{extension}"));
            if dir.join(&path).is_file() {
                return Some((path, runtime));
            }
        }
    }
    None
}

struct NodeReader<'a> {
    dir: &'a Path,
    pack: &'a Pack,
    folder: &'a str,
    problems: Vec<String>,
}

impl NodeReader<'_> {
    fn node(&mut self, raw: &Value, at: &At) -> Result<Authored, LoadError> {
        let map = read::object(raw, at)?;
        let id = map
            .get("id")
            .and_then(Value::as_str)
            .map(crate::json::js_trim)
            .unwrap_or_default()
            .to_string();
        if id.is_empty() {
            return Err(at.child("id").error("missing required field 'id'"));
        }
        if id == "INPUTS" {
            return Err(at
                .child("id")
                .error("node id 'INPUTS' is reserved for the $INPUTS.<name> parameter surface"));
        }
        if crate::expr::scan::id_len(id.as_bytes()) != id.len() {
            return Err(at.child("id").error(format!(
                "node id '{id}' cannot be referenced as $<id>.output: start with a letter or underscore, then letters, digits, underscores or hyphens"
            )));
        }
        let at = At::new(at.file, format!("nodes.{id}"));
        for key in map.keys() {
            if UNSUPPORTED_MODES.contains(&key.as_str())
                || UNSUPPORTED_NODE_KEYS.contains(&key.as_str())
            {
                return Err(at.child(key).error(format!(
                    "'{key}' is not supported by this engine: the pack it runs does not use it"
                )));
            }
        }
        read::only_keys(map, &NODE_KEYS, &at)?;
        let selected: Vec<&str> = ["command", "prompt", "bash", "script", "include"]
            .into_iter()
            .filter(|mode| match map.get(*mode) {
                Some(Value::String(text)) => !crate::json::js_trim(text).is_empty(),
                Some(Value::Null) | None => false,
                Some(_) => true,
            })
            .collect();
        let mode = match selected.as_slice() {
            [mode] => *mode,
            [] => {
                return Err(at.error(
                    "must have either 'command', 'prompt', 'bash', 'script', or 'include'",
                ));
            }
            _ => {
                return Err(at.error(
                    "'command', 'prompt', 'bash', 'script', and 'include' are mutually exclusive",
                ));
            }
        };
        let text = |name: &str| {
            read::get(map, name)
                .map(|v| read::string(v, &at.child(name)))
                .transpose()
        };
        let depends_on = match read::get(map, "depends_on") {
            Some(value) => read::string_list(value, &at.child("depends_on"))?,
            None => Vec::new(),
        };
        let when = text("when")?;
        let trigger_rule = read::get(map, "trigger_rule")
            .map(|v| parse_trigger_rule(v, &at.child("trigger_rule")))
            .transpose()?;
        let with = match read::get(map, "with") {
            None => Map::new(),
            Some(value) => {
                if matches!(mode, "prompt" | "bash") {
                    return Err(at.child("with").error(format!(
                        "'with' is not read by a '{mode}' node; use a command or script node"
                    )));
                }
                let here = at.child("with");
                let with = read::object(value, &here)?.clone();
                for (name, value) in &with {
                    if !read::is_input_name(name) {
                        return Err(here.child(name).error("is not a valid input name"));
                    }
                    if let Some(directive) =
                        value.as_object().filter(|map| map.contains_key("from"))
                    {
                        read::only_keys(directive, &["from", "if_skipped"], &here.child(name))?;
                        if directive
                            .get("from")
                            .and_then(Value::as_str)
                            .is_none_or(str::is_empty)
                        {
                            return Err(here
                                .child(name)
                                .child("from")
                                .error("'from' must be a non-empty $node.output reference"));
                        }
                    }
                }
                with
            }
        };
        if mode == "include" && !map.contains_key("fan_out") {
            if map.contains_key("mutates_checkout") {
                return Err(at.child("mutates_checkout").error(format!(
                    "Node '{id}': 'mutates_checkout' is not supported on an include node: a composed block shares the run's single checkout, so concurrency safety is the composing workflow's to declare. Set it at workflow level, or use a 'workflow:' node when you want a separate governed run."
                )));
            }
            for key in [
                "display",
                "model",
                "context",
                "output_format",
                "allowed_tools",
                "denied_tools",
                "needs",
                "retry",
            ] {
                if map.contains_key(key) {
                    return Err(at.child(key).error(format!(
                        "'{key}' has no effect on an include node: it expands into the included workflow's nodes; declare it on those nodes instead"
                    )));
                }
            }
            let block = crate::json::js_trim(&read::string(&map["include"], &at.child("include"))?)
                .to_string();
            return Ok(Authored::Include(Include {
                id,
                block: self.qualify(&block),
                depends_on,
                when,
                trigger_rule,
                with,
            }));
        }
        let model = read::get(map, "model")
            .map(|v| parse_model(v, &at.child("model")))
            .transpose()?;
        let context = match read::get(map, "context") {
            None => None,
            Some(Value::String(name)) => Some(match name.as_str() {
                "fresh" => NodeContext::Fresh,
                "shared" => NodeContext::Shared,
                "same" => NodeContext::Same,
                other => {
                    return Err(at.child("context").error(format!(
                        "must be fresh, shared, same or {{ resume: <node> }}, got '{other}'"
                    )));
                }
            }),
            Some(Value::Object(resume)) => {
                let node = resume
                    .get("resume")
                    .and_then(Value::as_str)
                    .map(crate::json::js_trim)
                    .filter(|n| !n.is_empty());
                Some(NodeContext::Resume(
                    node.ok_or_else(|| {
                        at.child("context.resume")
                            .error("'context.resume' must name a node")
                    })?
                    .to_string(),
                ))
            }
            Some(other) => {
                return Err(at.child("context").error(format!(
                    "must be fresh, shared, same or {{ resume: <node> }}, got {}",
                    read::describe(other)
                )));
            }
        };
        if context.is_some() && !matches!(mode, "command" | "prompt") {
            let message = match context {
                Some(NodeContext::Resume(_)) => {
                    "'context.resume' is only supported on command and prompt nodes"
                }
                _ => "'context: same' is only supported on command and prompt nodes",
            };
            return Err(at.child("context").error(message));
        }
        let output_format = match read::get(map, "output_format") {
            None => None,
            Some(value) => Some(Value::Object(
                read::object(value, &at.child("output_format"))?.clone(),
            )),
        };
        let list = |name: &str| {
            read::get(map, name)
                .map(|v| read::string_list(v, &at.child(name)))
                .transpose()
        };
        let display = match read::get(map, "display") {
            None => None,
            Some(value) => display(value),
        };
        let kind = match mode {
            "command" => {
                let name =
                    crate::json::js_trim(&read::string(&map["command"], &at.child("command"))?)
                        .to_string();
                let path = PathBuf::from(self.folder)
                    .join("commands")
                    .join(format!("{name}.md"));
                let valid = !name.contains('/')
                    && !name.contains('\\')
                    && !name.contains("..")
                    && !name.starts_with('.');
                let prompt = match read_text(self.dir, &path) {
                    Ok(prompt) if valid && !prompt.trim().is_empty() => prompt,
                    Ok(_) if valid => {
                        self.problems.push(format!(
                            "Node '{id}': command '{name}' is empty ({})",
                            path.display()
                        ));
                        String::new()
                    }
                    _ => {
                        self.problems.push(format!(
                            "Node '{id}': command '{name}' was not found at {}",
                            path.display()
                        ));
                        String::new()
                    }
                };
                NodeKind::Agent {
                    prompt,
                    command: Some(name),
                }
            }
            "prompt" => NodeKind::Agent {
                prompt: read::string(&map["prompt"], &at.child("prompt"))?,
                command: None,
            },
            "bash" => {
                if map.contains_key("runtime") {
                    return Err(at
                        .child("runtime")
                        .error("'runtime' belongs to a script node; a bash node runs in sh"));
                }
                NodeKind::Exec {
                    runtime: Runtime::Sh,
                    script: trimmed(&map["bash"], &at.child("bash"))?,
                    named: None,
                }
            }
            "script" => {
                let script = trimmed(&map["script"], &at.child("script"))?;
                let declared = match read::get(map, "runtime")
                    .map(|v| read::string(v, &at.child("runtime")))
                    .transpose()?
                    .as_deref()
                {
                    Some("bun") => Runtime::Bun,
                    Some("uv") => Runtime::Uv,
                    Some(other) => {
                        return Err(at
                            .child("runtime")
                            .error(format!("must be bun or uv, got '{other}'")));
                    }
                    None => {
                        return Err(at
                            .child("runtime")
                            .error("a script node names its runtime: bun or uv"));
                    }
                };
                if is_inline_script(&script) {
                    NodeKind::Exec {
                        runtime: declared,
                        script,
                        named: None,
                    }
                } else {
                    let named = match find_script(self.dir, self.folder, &script) {
                        Some((path, _)) => Some(NamedScript {
                            name: script.clone(),
                            path,
                        }),
                        None => {
                            self.problems.push(format!(
                                "Named script '{script}' was not found in {}/{}/scripts/ or {}/.shared/scripts/.",
                                self.pack.key, self.folder, self.pack.key
                            ));
                            None
                        }
                    };
                    NodeKind::Exec {
                        runtime: declared,
                        script,
                        named,
                    }
                }
            }
            _ => {
                if map.contains_key("mutates_checkout") {
                    return Err(at.child("mutates_checkout").error(format!(
                        "Node '{id}': 'mutates_checkout' is not supported on a composed fan-out node: its instances run inside this run and share its checkout. Set 'fan_out.max_parallel: 1' to run them one at a time, or use a 'workflow:' fan-out for separate governed runs."
                    )));
                }
                let here = at.child("fan_out");
                let fan_out = read::object(&map["fan_out"], &here)?;
                read::only_keys(fan_out, &["items", "as", "max_parallel", "join"], &here)?;
                let items = fan_out
                    .get("items")
                    .and_then(Value::as_str)
                    .filter(|items| !items.is_empty());
                let items = items.ok_or_else(|| {
                    here.child("items").error(
                        "'fan_out.items' must reference a node output that produces a JSON array",
                    )
                })?;
                let max_parallel = match fan_out.get("max_parallel") {
                    None | Some(Value::Null) => MaxParallel::Count(5),
                    Some(Value::String(all)) if all == "all" => MaxParallel::All,
                    Some(value) => {
                        MaxParallel::Count(read::positive(value, &here.child("max_parallel"))?)
                    }
                };
                let join = match read::get(fan_out, "join")
                    .map(|v| read::string(v, &here.child("join")))
                    .transpose()?
                {
                    None => "all_done".to_string(),
                    Some(join)
                        if ["all_success", "all_done", "first_success"]
                            .contains(&join.as_str()) =>
                    {
                        join
                    }
                    Some(other) => {
                        return Err(here.child("join").error(format!(
                            "must be all_success, all_done or first_success, got '{other}'"
                        )));
                    }
                };
                let block =
                    crate::json::js_trim(&read::string(&map["include"], &at.child("include"))?)
                        .to_string();
                NodeKind::ComposeFanOut {
                    include: self.qualify(&block),
                    items: items.to_string(),
                    each_as: read::get(fan_out, "as")
                        .map(|v| read::string(v, &here.child("as")))
                        .transpose()?,
                    max_parallel,
                    join,
                }
            }
        };
        if mode != "include" && map.contains_key("fan_out") {
            return Err(at
                .child("fan_out")
                .error("'fan_out' belongs to an include node"));
        }
        if mode != "script" && mode != "bash" && map.contains_key("runtime") {
            return Err(at
                .child("runtime")
                .error("'runtime' belongs to a script node"));
        }
        Ok(Authored::Node(Node {
            id,
            kind,
            depends_on,
            when,
            trigger_rule,
            model,
            context,
            output_format,
            retry: read::get(map, "retry")
                .map(|v| parse_retry(v, &at.child("retry")))
                .transpose()?,
            mutates_checkout: read::get(map, "mutates_checkout")
                .map(|v| read::boolean(v, &at.child("mutates_checkout")))
                .transpose()?,
            allowed_tools: list("allowed_tools")?,
            denied_tools: list("denied_tools")?,
            needs: list("needs")?.unwrap_or_default(),
            with,
            display,
            composed: None,
        }))
    }

    /// The qualified name of a workflow another workflow names.
    fn qualify(&self, name: &str) -> String {
        self.pack.qualify(name)
    }
}

/// A node's `display:`; one that is not `{ label, text? }` is dropped, as Legacy drops it.
fn display(value: &Value) -> Option<Value> {
    let map = value.as_object()?;
    let within = |text: &str, max: usize| !text.is_empty() && text.encode_utf16().count() <= max;
    let label = map
        .get("label")
        .and_then(Value::as_str)
        .map(crate::json::js_trim)
        .filter(|l| within(l, 80))?;
    let mut display = Map::new();
    display.insert("label".to_string(), Value::String(label.to_string()));
    match map.get("text") {
        None => {}
        Some(Value::String(text)) if within(crate::json::js_trim(text), 160) => {
            display.insert(
                "text".to_string(),
                Value::String(crate::json::js_trim(text).to_string()),
            );
        }
        Some(_) => return None,
    }
    Some(Value::Object(display))
}

fn read_workflow(dir: &Path, pack: &Pack, name: &str, file: &Path) -> Result<Workflow, LoadError> {
    let at = At::new(file, "");
    let text =
        read_text(dir, file).map_err(|error| at.error(format!("could not be read: {error}")))?;
    let raw =
        crate::yaml::parse(&text).map_err(|error| at.error(format!("not valid YAML: {error}")))?;
    let map = read::object(&raw, &at)?;
    read::only_keys(map, &WORKFLOW_KEYS, &at).map_err(|error| LoadError {
        message: format!(
            "{}; this engine reads only the workflow keys the pack it runs uses",
            error.message
        ),
        ..error
    })?;
    let declared = map.get("name").and_then(Value::as_str).unwrap_or_default();
    if declared != name {
        return Err(at.child("name").error(format!(
            "the manifest lists this file as workflow '{name}', but it names itself '{declared}'"
        )));
    }
    let description = match read::get(map, "description") {
        Some(value) => read::string(value, &at.child("description"))?,
        None => return Err(at.child("description").error("is required")),
    };
    let folder = file.parent().and_then(Path::to_str).unwrap_or_default();
    let nodes_at = at.child("nodes");
    let raw_nodes = read::list(map.get("nodes").unwrap_or(&Value::Null), &nodes_at)?;
    if raw_nodes.is_empty() {
        return Err(nodes_at.error("a workflow has at least one node"));
    }
    let mut reader = NodeReader {
        dir,
        pack,
        folder,
        problems: Vec::new(),
    };
    let mut authored = Vec::new();
    for (index, raw) in raw_nodes.iter().enumerate() {
        authored.push(reader.node(raw, &nodes_at.index(index))?);
    }
    Ok(Workflow {
        name: name.to_string(),
        qualified: pack.qualify(name),
        file: file.to_path_buf(),
        description,
        model: read::get(map, "model")
            .map(|v| parse_model(v, &at.child("model")))
            .transpose()?,
        observes: read::get(map, "observes")
            .map(|v| read::boolean(v, &at.child("observes")))
            .transpose()?
            == Some(true),
        inputs: read::get(map, "inputs")
            .map(|v| parse_inputs(v, &at.child("inputs"), pack))
            .transpose()?,
        returns: read::get(map, "returns")
            .map(|v| parse_returns(v, &at.child("returns")))
            .transpose()?,
        display: match read::get(map, "display") {
            Some(value) => Some(Value::Object(
                read::object(value, &at.child("display"))?.clone(),
            )),
            None => None,
        },
        authored,
        nodes: Vec::new(),
        layers: Vec::new(),
        sinks: Vec::new(),
        file_setting_reads: Vec::new(),
        problems: reader.problems,
    })
}

/// Notes what a workflow file holds that the loader drops: a node `display` that is not
/// `{ label, text? }`.
fn collect_warnings(dir: &Path, file: &Path, warnings: &mut Vec<String>) {
    let Ok(text) = read_text(dir, file) else {
        return;
    };
    let Ok(raw) = crate::yaml::parse(&text) else {
        return;
    };
    for node in raw
        .get("nodes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let id = node.get("id").and_then(Value::as_str).unwrap_or("?");
        let Some(display) = node.get("display").filter(|d| !d.is_null()) else {
            continue;
        };
        let label = display
            .get("label")
            .and_then(Value::as_str)
            .map(crate::json::js_trim)
            .unwrap_or_default();
        let text_ok = match display.get("text") {
            None => true,
            Some(Value::String(text)) => {
                !crate::json::js_trim(text).is_empty() && text.encode_utf16().count() <= 160
            }
            Some(_) => false,
        };
        if label.is_empty() || label.encode_utf16().count() > 80 || !text_ok {
            warnings.push(format!(
                "{}: Node '{id}': display is invalid and ignored, expected {{ label, text? }}",
                file.display()
            ));
        }
        for key in display.as_object().into_iter().flat_map(Map::keys) {
            if key != "label" && key != "text" {
                warnings.push(format!(
                    "{}: Node '{id}': unknown display key '{key}' is ignored",
                    file.display()
                ));
            }
        }
    }
}
