use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::value::{Json, js_length};

/// How a node that produced (or did not produce) an output ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputState {
    /// The node completed; its output can be read.
    Completed,
    /// The node failed; its leftover output is never trusted.
    Failed,
    /// The node was skipped; it has no output.
    Skipped,
    /// The node has not settled; it has no output yet.
    Pending,
}

/// What an upstream node left for the nodes that reference it.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeOutput {
    /// How the node ended.
    pub state: OutputState,
    /// The node's output as text: what `$node.output` inserts.
    pub output: String,
    /// The parsed result of a node that declared an `output_format`.
    pub structured_output: Option<Json>,
    /// Every object-field path the node's `output_format` declares; `None` reads the output
    /// without a contract (see [`crate::schema::declared_output_paths`]).
    pub declared_output_paths: Option<Vec<Vec<String>>>,
    /// The failure message of a failed node, quoted in the errors of its readers.
    pub error: Option<String>,
}

impl NodeOutput {
    /// A completed node whose output is plain text.
    pub fn text(output: impl Into<String>) -> Self {
        Self {
            state: OutputState::Completed,
            output: output.into(),
            structured_output: None,
            declared_output_paths: None,
            error: None,
        }
    }

    /// A completed node with a structured result; its text is the result's canonical text.
    pub fn structured(value: Json, declared_output_paths: Option<Vec<Vec<String>>>) -> Self {
        Self {
            state: OutputState::Completed,
            output: value.canonical_text(),
            structured_output: Some(value),
            declared_output_paths,
            error: None,
        }
    }

    /// A node that was skipped.
    pub fn skipped() -> Self {
        Self {
            state: OutputState::Skipped,
            output: String::new(),
            structured_output: None,
            declared_output_paths: None,
            error: None,
        }
    }

    /// A node that failed with `error`.
    pub fn failed(error: impl Into<String>) -> Self {
        Self {
            state: OutputState::Failed,
            output: String::new(),
            structured_output: None,
            declared_output_paths: None,
            error: Some(error.into()),
        }
    }
}

/// The outputs a node can reference, by node id as the run knows it.
pub type NodeOutputs = BTreeMap<String, NodeOutput>;

/// How resolved values are embedded in the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// A prompt: every variable, `$INPUTS.<name>` included, inserted raw.
    Prompt,
    /// A script body: engine variables and node outputs raw; user-controlled variables and
    /// `$INPUTS` stay literal, they reach the script through its environment.
    Script,
    /// A bash body: as a script body, with node outputs single-quoted for the shell.
    Shell,
}

/// A substitution that cannot be honoured. The node fails before anything runs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TemplateError(pub String);

/// The values a template resolves against.
#[derive(Debug, Clone)]
pub struct TemplateContext<'a> {
    /// `$WORKFLOW_ID`: the run's id.
    pub workflow_id: &'a str,
    /// `$ARTIFACTS_DIR`: the run's artifact directory.
    pub artifacts_dir: &'a Path,
    /// `$STATE_DIR`: the project's state directory; referencing it without one fails.
    pub state_dir: Option<&'a Path>,
    /// `$PACK_DIR`: the pack that authored the node; referencing it outside a pack fails.
    pub pack_dir: Option<&'a Path>,
    /// `$NODE_SCRATCH_DIR`: the node invocation's own scratch directory.
    pub node_scratch_dir: Option<&'a Path>,
    /// `$BASE_BRANCH`; referencing it while empty fails.
    pub base_branch: &'a str,
    /// `$DOCS_DIR`; `docs/` when empty.
    pub docs_dir: &'a str,
    /// `$USER_MESSAGE` and `$ARGUMENTS`: what the run was started with.
    pub user_message: &'a str,
    /// `$CONTEXT`, `$EXTERNAL_CONTEXT` and `$ISSUE_CONTEXT`; empty when there is none.
    pub issue_context: Option<&'a str>,
    /// The `$INPUTS` bag; `None` is a run with no declared inputs.
    pub inputs: Option<&'a BTreeMap<String, Json>>,
    /// The upstream outputs `$node.output` reads.
    pub outputs: &'a NodeOutputs,
    /// Node ids as a template writes them, mapped to the ids `outputs` uses: the renames
    /// include expansion made (a block's local id, an include's primary sink).
    pub output_aliases: &'a BTreeMap<String, String>,
}

impl<'a> TemplateContext<'a> {
    fn spill_dir(&self) -> PathBuf {
        self.artifacts_dir
            .join(ENGINE_SUBDIR)
            .join("node-output-spills")
    }
}

/// The engine-private child of a run's artifact directory. the original name is kept: a pack's
/// script that lists `$ARTIFACTS_DIR` may already skip it
/// (`RUN_ARTIFACTS_ENGINE_SUBDIR` in the workflow contract).
pub const ENGINE_SUBDIR: &str = ".foundry";

/// Above this many UTF-16 units a value substituted into a bash body goes to a file that
/// the body reads with `$(cat ...)` (`NODE_OUTPUT_FILE_THRESHOLD` in
/// the workflow contract).
const NODE_OUTPUT_FILE_THRESHOLD: usize = 32_768;

/// What [`substitute`] returns besides the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Substituted {
    /// The template with every reference resolved.
    pub text: String,
    /// True when a context variable was replaced by a non-empty issue context, so the
    /// caller does not append the context a second time.
    pub context_substituted: bool,
}

/// Resolve every variable and reference of `template` for `surface`.
pub fn substitute(
    template: &str,
    surface: Surface,
    context: &TemplateContext<'_>,
) -> Result<Substituted, TemplateError> {
    assert_supported_output_refs(template)?;
    let mut out = String::with_capacity(template.len());
    let mut copied = 0;
    let mut saw_context_variable = false;
    let mut search_from = 0;
    while let Some(offset) = template[search_from..].find('$') {
        let at = search_from + offset;
        let rest = &template[at + 1..];
        let mut next = at + 1;
        if let Some((consumed, value)) =
            resolve_at(rest, surface, context, &mut saw_context_variable)?
        {
            out.push_str(&template[copied..at]);
            out.push_str(&value);
            next = at + 1 + consumed;
            copied = next;
        }
        search_from = next;
    }
    out.push_str(&template[copied..]);
    Ok(Substituted {
        text: out,
        context_substituted: saw_context_variable
            && context.issue_context.is_some_and(|text| !text.is_empty()),
    })
}

/// A prompt as the provider receives it: the template substituted on the prompt surface,
/// with the issue context appended after a rule when it exists and no context variable
/// already carried it (`buildPromptWithContext` in
/// the workflow contract).
pub fn build_prompt(
    template: &str,
    context: &TemplateContext<'_>,
) -> Result<String, TemplateError> {
    let substituted = substitute(template, Surface::Prompt, context)?;
    match context.issue_context {
        Some(issue) if !issue.is_empty() && !substituted.context_substituted => {
            Ok(format!("{}\n\n---\n\n{issue}", substituted.text))
        }
        _ => Ok(substituted.text),
    }
}

/// The engine variables, in the original precedence order. Matching is a plain prefix test, as
/// the reference's `\$NAME` patterns are: `$ARTIFACTS_DIRECTORY` inserts the directory and
/// leaves `ECTORY`.
const ENGINE_VARIABLES: [&str; 10] = [
    "WORKFLOW_ID",
    "ARTIFACTS_DIR",
    "STATE_DIR",
    "ADOPTED_RUN_DIR",
    "PACK_DIR",
    "NODE_SCRATCH_DIR",
    "TYPED_ARTIFACTS_FILE",
    "NODE_OUTCOMES_FILE",
    "BASE_BRANCH",
    "DOCS_DIR",
];

/// User-controlled text variables, substituted on the prompt surface only.
const TEXT_VARIABLES: [&str; 5] = [
    "USER_MESSAGE",
    "ARGUMENTS",
    "LOOP_USER_INPUT",
    "REJECTION_REASON",
    "LOOP_PREV_OUTPUT",
];

/// Context variables: prompt surface only, and only when not followed by a name character.
const CONTEXT_VARIABLES: [&str; 3] = ["CONTEXT", "EXTERNAL_CONTEXT", "ISSUE_CONTEXT"];

/// Resolve the reference that starts right after a `$`: how many bytes of `rest` it spans
/// and the text it becomes, or `None` when the `$` is literal.
fn resolve_at(
    rest: &str,
    surface: Surface,
    context: &TemplateContext<'_>,
    saw_context_variable: &mut bool,
) -> Result<Option<(usize, String)>, TemplateError> {
    for name in ENGINE_VARIABLES {
        if rest.starts_with(name) {
            return Ok(Some((name.len(), engine_variable(name, context)?)));
        }
    }
    if surface == Surface::Prompt {
        for name in TEXT_VARIABLES {
            if rest.starts_with(name) {
                let value = match name {
                    "USER_MESSAGE" | "ARGUMENTS" => context.user_message,
                    // Loops and approval nodes are not ported: these are empty, as they
                    // are in Legacy outside a loop or a rejection.
                    _ => "",
                };
                return Ok(Some((name.len(), value.to_owned())));
            }
        }
        if let Some(after_scope) = rest.strip_prefix("INPUTS.") {
            let name_len = input_name_len(after_scope);
            if name_len > 0 {
                let name = &after_scope[..name_len];
                let value = resolve_input(name, context.inputs)?;
                return Ok(Some(("INPUTS.".len() + name_len, value.canonical_text())));
            }
        }
        for name in CONTEXT_VARIABLES {
            if let Some(after) = rest.strip_prefix(name) {
                let followed_by_name_char = after
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
                if !followed_by_name_char {
                    *saw_context_variable = true;
                    return Ok(Some((
                        name.len(),
                        context.issue_context.unwrap_or("").to_owned(),
                    )));
                }
            }
        }
    }
    if let Some(reference) = parse_output_ref(rest) {
        let value = output_ref_text(&reference, surface == Surface::Shell, context)?;
        return Ok(Some((reference.len, value)));
    }
    Ok(None)
}

fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn engine_variable(name: &str, context: &TemplateContext<'_>) -> Result<String, TemplateError> {
    let missing = |message: &str| Err(TemplateError(message.to_owned()));
    match name {
        "WORKFLOW_ID" => Ok(context.workflow_id.to_owned()),
        "ARTIFACTS_DIR" => Ok(path_text(context.artifacts_dir)),
        "STATE_DIR" => match context.state_dir {
            Some(dir) => Ok(path_text(dir)),
            None => missing(
                "$STATE_DIR is referenced but no state directory was resolved for this run. \
                 $STATE_DIR is only available inside a workflow run; if you are seeing this from a workflow node, \
                 please report it as a bug.",
            ),
        },
        "ADOPTED_RUN_DIR" => missing(
            "$ADOPTED_RUN_DIR is referenced but this run did not adopt a prior run. \
             Adopting a run is not part of this engine.",
        ),
        "PACK_DIR" => match context.pack_dir {
            Some(dir) => Ok(path_text(dir)),
            None => missing(
                "$PACK_DIR is referenced but this node's workflow was not loaded from a pack. \
                 $PACK_DIR names the pack folder of a packaged workflow.",
            ),
        },
        "NODE_SCRATCH_DIR" => match context.node_scratch_dir {
            Some(dir) => Ok(path_text(dir)),
            None => missing(
                "$NODE_SCRATCH_DIR is referenced outside a node invocation. \
                 It names the running node invocation's own scratch directory; \
                 if you are seeing this from a workflow node, please report it as a bug.",
            ),
        },
        "TYPED_ARTIFACTS_FILE" => missing(
            "$TYPED_ARTIFACTS_FILE is referenced but this invocation has no typed-artifact listing. \
             Typed-artifact listings are not part of this engine.",
        ),
        "NODE_OUTCOMES_FILE" => missing(
            "$NODE_OUTCOMES_FILE is referenced but this invocation has no node-outcome listing. \
             Node-outcome listings are not part of this engine.",
        ),
        "BASE_BRANCH" => {
            if context.base_branch.is_empty() {
                missing(
                    "No base branch could be resolved for this run, but $BASE_BRANCH is referenced. \
                     Set the project's default branch.",
                )
            } else {
                Ok(context.base_branch.to_owned())
            }
        }
        // "DOCS_DIR"; the list above is closed.
        _ => Ok(if context.docs_dir.is_empty() {
            "docs/".to_owned()
        } else {
            context.docs_dir.to_owned()
        }),
    }
}

/// How many bytes of `text` an input name spans: `[a-zA-Z_][a-zA-Z0-9_-]*`, 0 when none.
fn input_name_len(text: &str) -> usize {
    let mut len = 0;
    for (index, character) in text.char_indices() {
        let allowed = if index == 0 {
            character.is_ascii_alphabetic() || character == '_'
        } else {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        };
        if !allowed {
            break;
        }
        len = index + character.len_utf8();
    }
    len
}

/// The value of `$INPUTS.<name>`; an unknown name fails with the reference's hint.
pub fn resolve_input<'a>(
    name: &str,
    inputs: Option<&'a BTreeMap<String, Json>>,
) -> Result<&'a Json, TemplateError> {
    if let Some(value) = inputs.and_then(|bag| bag.get(name)) {
        return Ok(value);
    }
    let known: Vec<&str> = inputs
        .map(|bag| bag.keys().map(String::as_str).collect())
        .unwrap_or_default();
    let hint = find_similar(name, &known);
    let list = |names: &[&str]| {
        names
            .iter()
            .map(|candidate| format!("$INPUTS.{candidate}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let suffix = if !hint.is_empty() {
        format!(" Did you mean {}?", list(&hint))
    } else if !known.is_empty() {
        format!(" Available inputs: {}.", list(&known))
    } else {
        " This run has no declared inputs.".to_owned()
    };
    Err(TemplateError(format!(
        "Unknown input '$INPUTS.{name}'.{suffix}"
    )))
}

/// One `$node.output[.path]` reference found in a text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct OutputRef<'a> {
    /// The node id as written.
    node: &'a str,
    /// The dotted field path, when there is one.
    field: Option<&'a str>,
    /// Bytes of the text after the `$` the reference spans.
    len: usize,
}

/// Parse `<id>.output[.a.b]` at the start of `rest` (the text after a `$`).
fn parse_output_ref(rest: &str) -> Option<OutputRef<'_>> {
    let id_len = input_name_len(rest);
    if id_len == 0 {
        return None;
    }
    let after_id = &rest[id_len..];
    let after_output = after_id.strip_prefix(".output")?;
    let base_len = id_len + ".output".len();
    let mut field_len = 0;
    let mut cursor = after_output;
    // Each further segment is `.` followed by `[a-zA-Z_][a-zA-Z0-9_]*`; a dot that starts no
    // segment (a sentence's full stop) is left as text.
    while let Some(after_dot) = cursor.strip_prefix('.') {
        let segment_len = field_segment_len(after_dot);
        if segment_len == 0 {
            break;
        }
        field_len += 1 + segment_len;
        cursor = &after_dot[segment_len..];
    }
    let field = (field_len > 0).then(|| &after_output[1..field_len]);
    Some(OutputRef {
        node: &rest[..id_len],
        field,
        len: base_len + field_len,
    })
}

fn field_segment_len(text: &str) -> usize {
    let mut len = 0;
    for (index, character) in text.char_indices() {
        let allowed = if index == 0 {
            character.is_ascii_alphabetic() || character == '_'
        } else {
            character.is_ascii_alphanumeric() || character == '_'
        };
        if !allowed {
            break;
        }
        len = index + character.len_utf8();
    }
    len
}

/// Reject indexing, optional chaining and wildcards after a field path before any valid
/// prefix can be substituted (`assertSupportedOutputRefs`).
fn assert_supported_output_refs(text: &str) -> Result<(), TemplateError> {
    let mut search_from = 0;
    while let Some(offset) = text[search_from..].find('$') {
        let at = search_from + offset;
        search_from = at + 1;
        let Some(reference) = parse_output_ref(&text[at + 1..]) else {
            continue;
        };
        if reference.node == "INPUTS" || reference.field.is_none() {
            continue;
        }
        let after = &text[at + 1 + reference.len..];
        let mut following = after.chars();
        let unsupported = match following.next() {
            Some('[') => true,
            Some('?') => following.next() == Some('.'),
            Some('.') => following
                .next()
                .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '*' | '[')),
            _ => false,
        };
        if unsupported {
            let written = text[at..].split(char::is_whitespace).next().unwrap_or("");
            return Err(TemplateError(format!(
                "Unsupported output reference '{written}': use '$node.output[.a.b]' or '$LOOP_PREV.node.output[.a.b]' with object-field dots only; indexing, wildcards, and expressions are unsupported."
            )));
        }
    }
    Ok(())
}

fn written_ref(reference: &OutputRef<'_>) -> String {
    match reference.field {
        Some(field) => format!("${}.output.{field}", reference.node),
        None => format!("${}.output", reference.node),
    }
}

/// The text a `$node.output[.path]` reference becomes on a prompt or script surface, or
/// shell-quoted for a bash body.
fn output_ref_text(
    reference: &OutputRef<'_>,
    for_shell: bool,
    context: &TemplateContext<'_>,
) -> Result<String, TemplateError> {
    let written = written_ref(reference);
    let node_id = context
        .output_aliases
        .get(reference.node)
        .map_or(reference.node, String::as_str);
    let empty = || {
        if for_shell {
            "''".to_owned()
        } else {
            String::new()
        }
    };
    let Some(output) = context.outputs.get(node_id) else {
        return match reference.field {
            Some(_) => Err(unknown_node_error(
                reference.node,
                &written,
                context.outputs,
            )),
            // The whole-text form to an unknown node stays lenient, as it always was.
            None => Ok(empty()),
        };
    };
    let Some(field) = reference.field else {
        if output.state == OutputState::Failed {
            return Err(TemplateError(format!(
                "'${node}.output' references node '{node}', but it failed ({error}), so its output cannot be spliced into this node's prompt/script — a failed producer's stale output is never trusted. Fix the failure, or guard this node with a 'when:' condition that excludes the failed branch.",
                node = reference.node,
                error = output.error.as_deref().unwrap_or("no error recorded"),
            )));
        }
        return Ok(if for_shell {
            shell_quote_or_file(&output.output, reference.node, None, context)
        } else {
            output.output.clone()
        });
    };
    match resolve_output_field(output, reference.node, field, &written)? {
        None => Ok(empty()),
        // Numbers and booleans carry no shell metacharacter, so they go in unquoted.
        Some(value @ (Json::Number(_) | Json::Bool(_))) => Ok(value.to_json_text()),
        Some(value) => {
            let text = value.canonical_text();
            Ok(if for_shell {
                shell_quote_or_file(&text, reference.node, Some(field), context)
            } else {
                text
            })
        }
    }
}

fn unknown_node_error(node: &str, written: &str, outputs: &NodeOutputs) -> TemplateError {
    let known: Vec<&str> = outputs.keys().map(String::as_str).collect();
    let candidates = find_similar(node, &known);
    let hint = if candidates.is_empty() {
        String::new()
    } else {
        format!(
            " Did you mean: {}?",
            candidates
                .iter()
                .map(|c| format!("'{c}'"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    TemplateError(format!(
        "'{written}' references node '{node}', but no node with that id has produced output at this point — the id is either unknown (a typo) or belongs to a node that has not run before this reference.{hint} Fix the id, or ensure '{node}' runs first (e.g. add it to depends_on)."
    ))
}

/// Single-quote a value for inline shell use: each `'` becomes `'\''`.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Shell-quote a value, or write a large one under the run's engine directory and return a
/// `$(cat ...)` that reads it (`shellQuoteOrFile` in
/// the workflow contract).
fn shell_quote_or_file(
    value: &str,
    node: &str,
    field: Option<&str>,
    context: &TemplateContext<'_>,
) -> String {
    if js_length(value) <= NODE_OUTPUT_FILE_THRESHOLD {
        return shell_quote(value);
    }
    let directory = context.spill_dir();
    let name = match field {
        Some(field) => format!("{}.{node}.{field}.nodeoutput", uuid::Uuid::new_v4()),
        None => format!("{}.{node}.nodeoutput", uuid::Uuid::new_v4()),
    };
    let path = directory.join(name);
    let written = std::fs::create_dir_all(&directory).and_then(|()| std::fs::write(&path, value));
    match written {
        Ok(()) => format!("$(cat {})", shell_quote(&path.to_string_lossy())),
        // A spill that cannot be written falls back to the inline form, as the reference does.
        Err(_) => shell_quote(value),
    }
}

/// Strip a single markdown code fence some models and scripts wrap JSON in:
/// `^[\s\S]*?```(?:json)?\s*\n([\s\S]*?)\n\s*```[\s\S]*$`.
fn strip_fence(text: &str) -> Option<&str> {
    let open = text.find("```")?;
    let mut rest = &text[open + 3..];
    if let Some(after) = rest.strip_prefix("json") {
        rest = after;
    }
    // `\s*\n`: whitespace up to and including one line break.
    let newline = rest.find('\n')?;
    if !rest[..newline].trim().is_empty() {
        return None;
    }
    let body = &rest[newline + 1..];
    // The body ends at the first `\n\s*```.
    let mut search_from = 0;
    while let Some(offset) = body[search_from..].find('\n') {
        let line_break = search_from + offset;
        if body[line_break + 1..].trim_start().starts_with("```") {
            let inner = &body[..line_break];
            return (!inner.is_empty()).then_some(inner);
        }
        search_from = line_break + 1;
    }
    None
}

fn parse_output_object(text: &str) -> Option<Json> {
    if text.is_empty() {
        return None;
    }
    let candidate = strip_fence(text).unwrap_or(text);
    match Json::parse(candidate) {
        Ok(value @ Json::Object(_)) => Some(value),
        _ => None,
    }
}

/// Read `field` (a dotted path) from a producer's output under the no-silent-drop rules of
/// `resolveNodeOutputField` (the workflow contract). `None` is a
/// declared-optional field that is absent or null: it reads as empty.
pub fn resolve_output_field(
    output: &NodeOutput,
    node: &str,
    field: &str,
    written: &str,
) -> Result<Option<Json>, TemplateError> {
    let segments: Vec<&str> = field.split('.').collect();
    let noun = if field.contains('.') { "path" } else { "field" };
    let subject = format!("{noun} '{field}'");
    match output.state {
        OutputState::Skipped | OutputState::Pending => {
            return Err(TemplateError(format!(
                "'{written}' references {subject}, but node '{node}' did not run (skipped or pending), so it has no output to read. Guard this reference with a 'when:' condition, or fix the dependency."
            )));
        }
        OutputState::Failed => {
            return Err(TemplateError(format!(
                "'{written}' references {subject}, but node '{node}' failed, so its output cannot be trusted. Guard this reference with a 'when:' condition, or fix the failure."
            )));
        }
        OutputState::Completed => {}
    }
    // The declared contract authorizes the whole path before any value is read.
    if let Some(paths) = &output.declared_output_paths {
        for depth in 1..=segments.len() {
            let declared = paths.iter().any(|path| {
                path.len() == depth && path.iter().zip(&segments).all(|(have, want)| have == want)
            });
            if !declared {
                let segment = segments[depth - 1];
                return Err(TemplateError(format!(
                    "'{written}' references field '{segment}', which is not declared in node '{node}'s output_format schema. Add '{segment}' to the schema (and mark it optional if it can be absent), or fix the reference."
                )));
            }
        }
    }
    let declared = output.declared_output_paths.is_some();
    let structured = output
        .structured_output
        .as_ref()
        .filter(|value| matches!(value, Json::Object(_)));
    // Under a declared contract an absent key is a declared-optional field. A structured
    // result with no contract stays lenient for a single field only.
    let absent_is_empty = declared || (structured.is_some() && segments.len() == 1);
    match structured {
        Some(root) => walk_path(root, &segments, node, written, absent_is_empty, declared),
        None => {
            // No parseable object is never a declared-optional field: a declared schema
            // fails exactly as loudly as no schema.
            let Some(root) = parse_output_object(&output.output) else {
                return Err(unparseable_error(&output.output, node, field, written));
            };
            walk_path(&root, &segments, node, written, absent_is_empty, declared)
        }
    }
}

fn unparseable_error(output: &str, node: &str, field: &str, written: &str) -> TemplateError {
    let is_path = field.contains('.');
    let noun = if is_path { "path" } else { "field" };
    let named = if is_path {
        format!("path '{field}'")
    } else {
        format!("'{field}'")
    };
    let subject = format!("{noun} '{field}'");
    if matches!(Json::parse(output), Ok(Json::Array(_))) {
        return TemplateError(format!(
            "'{written}' references {subject}, but node '{node}' is a fan-out and its output is a JSON ARRAY of per-child results, not an object — there is no {named} on it. Reference '${node}.output' (the whole array) and read it in a script node."
        ));
    }
    TemplateError(format!(
        "'{written}' references {subject}, but node '{node}'s output is not a JSON object, so the {noun} cannot be read. Emit JSON containing {named}, or reference '${node}.output' (whole text) instead."
    ))
}

fn walk_path(
    root: &Json,
    segments: &[&str],
    node: &str,
    written: &str,
    absent_is_empty: bool,
    declared: bool,
) -> Result<Option<Json>, TemplateError> {
    let mut value = root;
    for segment in segments {
        let Json::Object(_) = value else {
            return Err(TemplateError(format!(
                "'{written}' cannot read segment '{segment}' because its parent is not an object. Dot paths cannot traverse scalars or arrays."
            )));
        };
        let Some(next) = value.get(segment) else {
            if absent_is_empty {
                return Ok(None);
            }
            return Err(TemplateError(format!(
                "'{written}' references field '{segment}', but node '{node}'s JSON output has no such key. Emit '{segment}' in the output, or fix the reference."
            )));
        };
        value = next;
        // A declared null is an optional value left empty, at any depth.
        if declared && value.is_null() {
            return Ok(None);
        }
    }
    Ok(Some(value.clone()))
}

/// A `with:` value as a pack writes it: a literal, a template, or the directive that names
/// a default for a producer that did not run.
#[derive(Debug, Clone, PartialEq)]
pub enum Binding {
    /// A literal or a template: a string that is exactly one `$INPUTS.<name>` or
    /// `$node.output[.field]` reference keeps the referenced value's type; any other string
    /// is substituted as a template; other values pass as they are.
    Value(Json),
    /// `{ from: '$node.output[.field]', if_skipped: <value> }`.
    From {
        /// Exactly one whole output reference.
        from: String,
        /// The value used when the producer was skipped or has not run; without one the
        /// node fails.
        if_skipped: Option<Json>,
    },
}

impl Binding {
    /// Read a `with:` value as it sits in a workflow file: an object with a `from` key is
    /// the directive, anything else a value.
    pub fn from_json(value: Json) -> Binding {
        if let Json::Object(members) = &value
            && let Some(Json::String(from)) = value.get("from")
            && members
                .iter()
                .all(|(key, _)| key == "from" || key == "if_skipped")
        {
            return Binding::From {
                from: from.clone(),
                if_skipped: value.get("if_skipped").cloned(),
            };
        }
        Binding::Value(value)
    }
}

/// Resolve a node's own `with:` map to logical values (`resolveNodeBindings` in
/// the workflow contract). `context.inputs` is the run's
/// input bag the bindings may reference.
pub fn resolve_bindings(
    consumer: &str,
    bindings: &[(String, Binding)],
    context: &TemplateContext<'_>,
) -> Result<Vec<(String, Json)>, TemplateError> {
    let mut resolved = Vec::with_capacity(bindings.len());
    for (name, binding) in bindings {
        let value = match binding {
            Binding::Value(value) => resolve_binding_value(value, context)?,
            Binding::From { from, if_skipped } => {
                resolve_directive(consumer, name, from, if_skipped.as_ref(), context)?
            }
        };
        resolved.push((name.clone(), value));
    }
    Ok(resolved)
}

/// The whole of a trimmed string as one `$INPUTS.<name>` reference.
pub(crate) fn whole_inputs_ref(text: &str) -> Option<&str> {
    let name = text.trim().strip_prefix("$INPUTS.")?;
    (input_name_len(name) == name.len() && !name.is_empty()).then_some(name)
}

/// The whole of a trimmed string as one `$node.output[.path]` reference.
fn whole_output_ref(text: &str) -> Option<OutputRef<'_>> {
    let rest = text.trim().strip_prefix('$')?;
    let reference = parse_output_ref(rest)?;
    (reference.len == rest.len()).then_some(reference)
}

fn resolve_binding_value(
    value: &Json,
    context: &TemplateContext<'_>,
) -> Result<Json, TemplateError> {
    let Json::String(text) = value else {
        return Ok(value.clone());
    };
    if let Some(name) = whole_inputs_ref(text) {
        return resolve_input(name, context.inputs).cloned();
    }
    if let Some(reference) = whole_output_ref(text) {
        let written = text.trim();
        let node_id = context
            .output_aliases
            .get(reference.node)
            .map_or(reference.node, String::as_str);
        match context.outputs.get(node_id) {
            Some(producer) => {
                return whole_ref_value(producer, reference.node, reference.field, written);
            }
            None => {
                return Err(match reference.field {
                    Some(_) => unknown_node_error(reference.node, written, context.outputs),
                    None => {
                        let known: Vec<&str> = context.outputs.keys().map(String::as_str).collect();
                        let candidates = find_similar(reference.node, &known);
                        let hint = if candidates.is_empty() {
                            String::new()
                        } else {
                            format!(
                                " Did you mean: {}?",
                                candidates
                                    .iter()
                                    .map(|c| format!("'{c}'"))
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            )
                        };
                        TemplateError(format!(
                            "Binding value '${node}.output' references node '{node}', but no node with that id has produced output at this point — the id is either unknown (a typo) or belongs to a node that has not run before this reference.{hint} Fix the id, or add '{node}' to depends_on.",
                            node = reference.node,
                        ))
                    }
                });
            }
        }
    }
    // A value is delivered as data, never as shell source: the prompt surface.
    Ok(Json::String(
        substitute(text, Surface::Prompt, context)?.text,
    ))
}

/// The logical value of one whole `$node.output[.field]` reference (`wholeRefLogicalValue`).
fn whole_ref_value(
    producer: &NodeOutput,
    node: &str,
    field: Option<&str>,
    written: &str,
) -> Result<Json, TemplateError> {
    let Some(field) = field else {
        if producer.state == OutputState::Failed {
            return Err(TemplateError(format!(
                "Binding value '${node}.output' references node '{node}', but it failed ({error}), so its output cannot be trusted. Fix the failure, or guard the referencing node with a 'when:' condition that excludes the failed branch.",
                error = producer.error.as_deref().unwrap_or("no error recorded"),
            )));
        }
        return Ok(match &producer.structured_output {
            Some(structured) => structured.clone(),
            None => Json::String(producer.output.clone()),
        });
    };
    Ok(resolve_output_field(producer, node, field, written)?
        .unwrap_or_else(|| Json::String(String::new())))
}

fn resolve_directive(
    consumer: &str,
    name: &str,
    from: &str,
    if_skipped: Option<&Json>,
    context: &TemplateContext<'_>,
) -> Result<Json, TemplateError> {
    let Some(reference) = whole_output_ref(from) else {
        return Err(TemplateError(format!(
            "Node '{consumer}' binding '{name}': 'from' must be exactly one whole '$node.output' or '$node.output.field' reference, got '{from}'."
        )));
    };
    let node_id = context
        .output_aliases
        .get(reference.node)
        .map_or(reference.node, String::as_str);
    let producer = context.outputs.get(node_id);
    let ran = producer
        .is_some_and(|output| !matches!(output.state, OutputState::Skipped | OutputState::Pending));
    let Some(producer) = producer.filter(|_| ran) else {
        // Presence decides: `if_skipped: null` (or false, 0, '') is a real declared default.
        return match if_skipped {
            Some(fallback) => Ok(fallback.clone()),
            None => Err(TemplateError(format!(
                "Node '{consumer}' binding '{name}' reads '{from}', but node '{node}' did not run (skipped or pending), so it has no output to read. Declare 'if_skipped:' on the binding to supply a default for that branch, or guard '{consumer}' with a 'when:' condition.",
                node = reference.node,
            ))),
        };
    };
    // A failed producer never falls back to `if_skipped`: that default is for a branch
    // that did not run, not for a result that cannot be trusted.
    if producer.state == OutputState::Failed {
        return Err(TemplateError(format!(
            "Node '{consumer}' binding '{name}' reads '{from}', but node '{node}' failed ({error}), so its output cannot be trusted. A binding never falls back to 'if_skipped' for a failed producer — fix the failure, or guard '{consumer}' with a 'when:' condition that excludes the failed branch.",
            node = reference.node,
            error = producer.error.as_deref().unwrap_or("no error recorded"),
        )));
    }
    whole_ref_value(producer, reference.node, reference.field, from.trim())
}

/// Classic Levenshtein distance, over characters.
fn levenshtein(left: &str, right: &str) -> usize {
    let left: Vec<char> = left.chars().collect();
    let right: Vec<char> = right.chars().collect();
    let mut previous: Vec<usize> = (0..=right.len()).collect();
    for (i, left_char) in left.iter().enumerate() {
        let mut current = vec![i + 1];
        for (j, right_char) in right.iter().enumerate() {
            let cost = usize::from(left_char != right_char);
            current.push(
                (previous[j + 1] + 1)
                    .min(current[j] + 1)
                    .min(previous[j] + cost),
            );
        }
        previous = current;
    }
    previous[right.len()]
}

/// Up to three candidates close to `name`, nearest first (`findSimilar` in
/// the workflow contract).
fn find_similar<'a>(name: &str, candidates: &[&'a str]) -> Vec<&'a str> {
    let threshold = 2.max(name.chars().count() * 3 / 10);
    let lowered = name.to_lowercase();
    let mut scored: Vec<(usize, &str)> = candidates
        .iter()
        .map(|candidate| (levenshtein(&lowered, &candidate.to_lowercase()), *candidate))
        .filter(|(distance, _)| *distance > 0 && *distance <= threshold)
        .collect();
    scored.sort_by_key(|(distance, _)| *distance);
    scored
        .into_iter()
        .take(3)
        .map(|(_, candidate)| candidate)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        inputs: BTreeMap<String, Json>,
        outputs: NodeOutputs,
        aliases: BTreeMap<String, String>,
        artifacts: PathBuf,
    }

    impl Fixture {
        fn new() -> Self {
            let mut inputs = BTreeMap::new();
            inputs.insert("item".to_owned(), Json::from("Fix the $WORKFLOW_ID bug"));
            inputs.insert("count".to_owned(), Json::from(3_i64));
            inputs.insert("land-on".to_owned(), Json::from("main"));
            let mut outputs = NodeOutputs::new();
            outputs.insert("base".to_owned(), NodeOutput::text("abc123"));
            let verdict = Json::parse(
                r#"{"outcome":"return","findings":[{"where":"a.rs","what":"it's wrong"}],"round":2,"ok":false,"note":null,"nested":{"deep":"x"}}"#,
            )
            .unwrap_or_default();
            outputs.insert(
                "verdict".to_owned(),
                NodeOutput::structured(
                    verdict,
                    Some(vec![
                        vec!["outcome".to_owned()],
                        vec!["findings".to_owned()],
                        vec!["round".to_owned()],
                        vec!["ok".to_owned()],
                        vec!["note".to_owned()],
                        vec!["growth".to_owned()],
                        vec!["nested".to_owned()],
                        vec!["nested".to_owned(), "deep".to_owned()],
                    ]),
                ),
            );
            outputs.insert(
                "plain".to_owned(),
                NodeOutput::text(r#"{"key":"value","n":1}"#),
            );
            outputs.insert("skipped".to_owned(), NodeOutput::skipped());
            outputs.insert("broken".to_owned(), NodeOutput::failed("exit 1"));
            Self {
                inputs,
                outputs,
                aliases: BTreeMap::new(),
                artifacts: std::env::temp_dir()
                    .join(format!("foundry-template-{}", uuid::Uuid::new_v4())),
            }
        }

        fn context(&self) -> TemplateContext<'_> {
            TemplateContext {
                workflow_id: "run-1",
                artifacts_dir: &self.artifacts,
                state_dir: None,
                pack_dir: Some(Path::new("/packs/software")),
                node_scratch_dir: Some(Path::new("/scratch/n1")),
                base_branch: "main",
                docs_dir: "",
                user_message: "do it",
                issue_context: None,
                inputs: Some(&self.inputs),
                outputs: &self.outputs,
                output_aliases: &self.aliases,
            }
        }
    }

    fn prompt(template: &str) -> Result<String, TemplateError> {
        let fixture = Fixture::new();
        substitute(template, Surface::Prompt, &fixture.context()).map(|done| done.text)
    }

    #[test]
    fn engine_variables_and_inputs_substitute_in_a_prompt() {
        assert_eq!(
            prompt("Run $WORKFLOW_ID in $PACK_DIR/policy, scratch $NODE_SCRATCH_DIR, docs $DOCS_DIR, on $BASE_BRANCH.").as_deref(),
            Ok("Run run-1 in /packs/software/policy, scratch /scratch/n1, docs docs/, on main.")
        );
        assert_eq!(
            prompt("n=$INPUTS.count on $INPUTS.land-on.").as_deref(),
            Ok("n=3 on main.")
        );
        assert_eq!(
            prompt("$USER_MESSAGE / $ARGUMENTS").as_deref(),
            Ok("do it / do it")
        );
    }

    #[test]
    fn an_inserted_value_is_never_scanned_again() {
        assert_eq!(
            prompt("Item: $INPUTS.item").as_deref(),
            Ok("Item: Fix the $WORKFLOW_ID bug")
        );
    }

    #[test]
    fn variables_match_as_plain_prefixes_and_other_dollars_stay() {
        assert_eq!(
            prompt("$WORKFLOW_IDS cost $5, $HOME and $p").as_deref(),
            Ok("run-1S cost $5, $HOME and $p")
        );
        assert_eq!(
            prompt("$CONTEXT_FILE and $CONTEXT.").as_deref(),
            Ok("$CONTEXT_FILE and .")
        );
    }

    #[test]
    fn an_unknown_input_fails_with_a_hint() {
        assert_eq!(
            prompt("$INPUTS.itme").unwrap_err().0,
            "Unknown input '$INPUTS.itme'. Did you mean $INPUTS.item?"
        );
        assert_eq!(
            prompt("$INPUTS.zzzzzzzz").unwrap_err().0,
            "Unknown input '$INPUTS.zzzzzzzz'. Available inputs: $INPUTS.count, $INPUTS.item, $INPUTS.land-on."
        );
    }

    #[test]
    fn output_references_read_text_fields_and_paths() {
        assert_eq!(prompt("base=$base.output.").as_deref(), Ok("base=abc123."));
        assert_eq!(
            prompt("$verdict.output.outcome/$verdict.output.round/$verdict.output.ok/$verdict.output.nested.deep").as_deref(),
            Ok("return/2/false/x")
        );
        assert_eq!(
            prompt("**$verdict.output.findings**").as_deref(),
            Ok(r#"**[{"where":"a.rs","what":"it's wrong"}]**"#)
        );
        // Declared but absent, and declared null: both read as empty.
        assert_eq!(
            prompt("[$verdict.output.growth][$verdict.output.note]").as_deref(),
            Ok("[][]")
        );
        // A producer without a contract has its text parsed.
        assert_eq!(
            prompt("$plain.output.key $plain.output.n").as_deref(),
            Ok("value 1")
        );
    }

    #[test]
    fn strict_field_rules_fail_loudly() {
        assert!(
            prompt("$verdict.output.typo")
                .unwrap_err()
                .0
                .contains("is not declared in node 'verdict's output_format schema")
        );
        assert!(
            prompt("$plain.output.missing")
                .unwrap_err()
                .0
                .contains("has no such key")
        );
        assert!(
            prompt("$base.output.field")
                .unwrap_err()
                .0
                .contains("is not a JSON object")
        );
        assert!(
            prompt("$skipped.output.x")
                .unwrap_err()
                .0
                .contains("did not run (skipped or pending)")
        );
        assert!(
            prompt("$broken.output.x")
                .unwrap_err()
                .0
                .contains("failed, so its output cannot be trusted")
        );
        assert!(
            prompt("$broken.output")
                .unwrap_err()
                .0
                .contains("but it failed (exit 1)")
        );
        assert!(
            prompt("$nobody.output.x")
                .unwrap_err()
                .0
                .contains("no node with that id has produced output")
        );
        // The whole-text form to an unknown node is lenient.
        assert_eq!(prompt("[$nobody.output]").as_deref(), Ok("[]"));
        assert_eq!(prompt("[$skipped.output]").as_deref(), Ok("[]"));
    }

    #[test]
    fn unsupported_path_syntax_is_rejected_before_substitution() {
        assert!(
            prompt("$verdict.output.findings[0]")
                .unwrap_err()
                .0
                .starts_with("Unsupported output reference '$verdict.output.findings[0]'")
        );
        assert!(prompt("$verdict.output.nested?.deep").is_err());
        assert!(prompt("$verdict.output.nested.3").is_err());
        // A sentence's full stop and a call-like note are text.
        assert_eq!(
            prompt("See $verdict.output.outcome. Next (note)").as_deref(),
            Ok("See return. Next (note)")
        );
    }

    #[test]
    fn a_shell_body_gets_quoted_outputs_and_literal_inputs() {
        let fixture = Fixture::new();
        let done = substitute(
            "head=$verdict.output.findings; n=$verdict.output.round; b=$base.output; e=$verdict.output.growth; u=$nobody.output; i=$INPUTS.item; m=$USER_MESSAGE; d=$ARTIFACTS_DIR",
            Surface::Shell,
            &fixture.context(),
        )
        .map(|done| done.text);
        let artifacts = fixture.artifacts.to_string_lossy().into_owned();
        assert_eq!(
            done.as_deref(),
            Ok(format!(
                r#"head='[{{"where":"a.rs","what":"it'\''s wrong"}}]'; n=2; b='abc123'; e=''; u=''; i=$INPUTS.item; m=$USER_MESSAGE; d={artifacts}"#
            )
            .as_str())
        );
    }

    #[test]
    fn a_script_body_gets_raw_outputs() {
        let fixture = Fixture::new();
        let done = substitute(
            "const b = '$base.output'; // $INPUTS.item",
            Surface::Script,
            &fixture.context(),
        );
        assert_eq!(
            done.map(|d| d.text).as_deref(),
            Ok("const b = 'abc123'; // $INPUTS.item")
        );
    }

    #[test]
    fn a_large_shell_value_is_spilled_to_a_file() {
        let mut fixture = Fixture::new();
        let large = "x".repeat(40_000);
        fixture
            .outputs
            .insert("big".to_owned(), NodeOutput::text(large.clone()));
        let done = substitute("v=$big.output", Surface::Shell, &fixture.context())
            .map(|d| d.text)
            .unwrap_or_default();
        let path = done
            .strip_prefix("v=$(cat '")
            .and_then(|rest| rest.strip_suffix("')"))
            .unwrap_or("");
        assert!(path.ends_with(".big.nodeoutput"), "{done}");
        assert!(path.contains("/.foundry/node-output-spills/"), "{done}");
        assert_eq!(std::fs::read_to_string(path).ok(), Some(large));
        let _ = std::fs::remove_dir_all(&fixture.artifacts);
    }

    #[test]
    fn aliases_rename_a_reference_to_the_run_id() {
        let mut fixture = Fixture::new();
        fixture
            .aliases
            .insert("review".to_owned(), "base".to_owned());
        let done = substitute("$review.output", Surface::Prompt, &fixture.context());
        assert_eq!(done.map(|d| d.text).as_deref(), Ok("abc123"));
    }

    #[test]
    fn the_issue_context_is_appended_once() {
        let fixture = Fixture::new();
        let mut context = fixture.context();
        context.issue_context = Some("Issue #4");
        assert_eq!(
            build_prompt("Do the work.", &context).as_deref(),
            Ok("Do the work.\n\n---\n\nIssue #4")
        );
        assert_eq!(
            build_prompt("About: $ISSUE_CONTEXT", &context).as_deref(),
            Ok("About: Issue #4")
        );
    }

    #[test]
    fn bindings_keep_types_for_whole_references_and_substitute_templates() {
        let fixture = Fixture::new();
        let bindings = vec![
            (
                "count".to_owned(),
                Binding::Value(Json::from("$INPUTS.count")),
            ),
            (
                "last".to_owned(),
                Binding::Value(Json::from(" $verdict.output ")),
            ),
            (
                "round".to_owned(),
                Binding::Value(Json::from("$verdict.output.round")),
            ),
            (
                "growth".to_owned(),
                Binding::Value(Json::from("$verdict.output.growth")),
            ),
            (
                "base".to_owned(),
                Binding::Value(Json::from("$base.output")),
            ),
            (
                "text".to_owned(),
                Binding::Value(Json::from("At $base.output: $verdict.output.findings")),
            ),
            ("literal".to_owned(), Binding::Value(Json::from(true))),
            (
                "stage".to_owned(),
                Binding::Value(Json::from("stage-check")),
            ),
            (
                "gone".to_owned(),
                Binding::from_json(Json::object([
                    ("from", Json::from("$skipped.output")),
                    ("if_skipped", Json::from("")),
                ])),
            ),
            (
                "there".to_owned(),
                Binding::from_json(Json::object([(
                    "from",
                    Json::from("$verdict.output.outcome"),
                )])),
            ),
        ];
        let resolved = resolve_bindings("end", &bindings, &fixture.context()).unwrap_or_default();
        let text: Vec<(String, String)> = resolved
            .iter()
            .map(|(name, value)| (name.clone(), value.canonical_text()))
            .collect();
        let expect = |name: &str| {
            text.iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        assert_eq!(expect("count"), Some("3"));
        assert!(
            expect("last")
                .is_some_and(|value| value.starts_with(r#"{"outcome":"return","findings""#))
        );
        assert_eq!(
            resolved
                .iter()
                .find(|(key, _)| key == "round")
                .map(|(_, value)| value.clone()),
            Some(Json::from(2_i64))
        );
        assert_eq!(expect("growth"), Some(""));
        assert_eq!(expect("base"), Some("abc123"));
        assert_eq!(
            expect("text"),
            Some(r#"At abc123: [{"where":"a.rs","what":"it's wrong"}]"#)
        );
        assert_eq!(expect("literal"), Some("true"));
        assert_eq!(expect("stage"), Some("stage-check"));
        assert_eq!(expect("gone"), Some(""));
        assert_eq!(expect("there"), Some("return"));
    }

    #[test]
    fn bindings_fail_for_unknown_failed_and_unguarded_producers() {
        let fixture = Fixture::new();
        let one = |binding: Binding| {
            resolve_bindings("end", &[("x".to_owned(), binding)], &fixture.context())
                .map_err(|error| error.0)
        };
        assert!(
            one(Binding::Value(Json::from("$nobody.output")))
                .unwrap_err()
                .contains("Binding value '$nobody.output' references node 'nobody'")
        );
        assert!(
            one(Binding::Value(Json::from("$broken.output")))
                .unwrap_err()
                .contains("but it failed (exit 1)")
        );
        assert!(
            one(Binding::From {
                from: "$skipped.output".to_owned(),
                if_skipped: None
            })
            .unwrap_err()
            .contains("Declare 'if_skipped:'")
        );
        assert!(
            one(Binding::From {
                from: "$broken.output".to_owned(),
                if_skipped: Some(Json::Null)
            })
            .unwrap_err()
            .contains("never falls back to 'if_skipped'")
        );
        assert!(
            one(Binding::From {
                from: "text $base.output".to_owned(),
                if_skipped: None
            })
            .unwrap_err()
            .contains("must be exactly one whole")
        );
    }

    #[test]
    fn a_fenced_json_output_is_read() {
        let mut fixture = Fixture::new();
        fixture.outputs.insert(
            "fenced".to_owned(),
            NodeOutput::text("Here it is:\n```json\n{\"key\": \"v\"}\n```\nDone."),
        );
        let done = substitute("$fenced.output.key", Surface::Prompt, &fixture.context());
        assert_eq!(done.map(|d| d.text).as_deref(), Ok("v"));
    }

    #[test]
    fn similar_names_are_ranked_by_distance() {
        assert_eq!(
            find_similar("verdit", &["verdict", "base", "verdicts"]),
            vec!["verdict", "verdicts"]
        );
        assert!(find_similar("same", &["same"]).is_empty());
    }
}
