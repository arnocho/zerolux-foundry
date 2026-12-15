use serde_json::Value;

use super::output::{Reason, output_ref_error};
use super::scan::{find_similar, id_len, inputs_ref_at, output_ref_at, path_len};
use super::{
    ExprError, ExprErrorKind, FieldResolution, NodeState, Scope, input_value, resolve_output_field,
};
use crate::json::{canonical_text, is_js_whitespace};

/// Where the substituted text goes, which decides what is substituted and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    /// An agent's prompt or a `with:` value: every variable, values spliced as they are.
    Prompt,
    /// A `bash:` body: engine variables and node outputs only, node outputs shell-quoted.
    /// `$INPUTS.<name>` and user-controlled text stay literal; they reach the script through
    /// its environment instead.
    Bash,
    /// A `script:` body: engine variables and node outputs only, spliced as they are.
    Script,
}

/// The text after substitution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    /// The substituted text.
    pub text: String,
    /// Whether the template named `$CONTEXT`, `$EXTERNAL_CONTEXT` or `$ISSUE_CONTEXT` and the
    /// scope had issue context to put there.
    pub context_substituted: bool,
}

/// Engine variables in the original order. None is a prefix of another, so the order only matters
/// for parity of reading.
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

/// The text variables a prompt may splice and the scope variable each reads.
const TEXT_VARIABLES: [(&str, &str); 5] = [
    ("USER_MESSAGE", "USER_MESSAGE"),
    ("ARGUMENTS", "USER_MESSAGE"),
    ("LOOP_USER_INPUT", "LOOP_USER_INPUT"),
    ("REJECTION_REASON", "REJECTION_REASON"),
    ("LOOP_PREV_OUTPUT", "LOOP_PREV_OUTPUT"),
];

const CONTEXT_VARIABLES: [&str; 3] = ["CONTEXT", "EXTERNAL_CONTEXT", "ISSUE_CONTEXT"];

/// the original maximum length, in UTF-16 units, of a node output spliced inline into a shell body.
const NODE_OUTPUT_FILE_THRESHOLD: usize = 32_768;

/// Single-quotes a value for a POSIX shell (`shellQuote` in `dag/shell-quote.ts`).
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn engine_variable(name: &str, scope: &dyn Scope) -> Result<String, ExprError> {
    let value = scope.variable(name).filter(|value| !value.is_empty());
    if let Some(value) = value {
        return Ok(value);
    }
    let message = match name {
        "DOCS_DIR" => return Ok("docs/".to_string()),
        "STATE_DIR" => "$STATE_DIR is referenced but no state directory was resolved for this run. $STATE_DIR is only available inside a workflow run; if you are seeing this from a workflow node, please report it as a bug.".to_string(),
        "ADOPTED_RUN_DIR" => "$ADOPTED_RUN_DIR is referenced but this run did not adopt a prior run. Start it with `workflow run <name> --adopt <run-id>` (or adopt_run_id on the API) to read an earlier run's artifacts by reference.".to_string(),
        "PACK_DIR" => "$PACK_DIR is referenced but this node's workflow was not loaded from a pack. $PACK_DIR names the pack folder of a packaged workflow (.foundry/workflows/<pack>/<workflow>/).".to_string(),
        "NODE_SCRATCH_DIR" => "$NODE_SCRATCH_DIR is referenced outside a node invocation. It names the running node invocation's own scratch directory; if you are seeing this from a workflow node, please report it as a bug.".to_string(),
        "TYPED_ARTIFACTS_FILE" => "$TYPED_ARTIFACTS_FILE is referenced but this invocation has no typed-artifact listing. It is available inside bash, script, agent, loop, and approval-rework nodes; if you are seeing this from one of those, please report it as a bug.".to_string(),
        "NODE_OUTCOMES_FILE" => "$NODE_OUTCOMES_FILE is referenced but this invocation has no node-outcome listing. It is available inside bash, script, agent, loop, and approval-rework nodes; if you are seeing this from one of those, please report it as a bug.".to_string(),
        "BASE_BRANCH" => "No base branch could be resolved for this run, but $BASE_BRANCH is referenced. For a new run, pass --base <branch>, set `worktree.baseBranch` in .foundry/config.yaml, or set the codebase default branch. An isolated child that reused a branch without its original child run record has no known base; start a new parent run. See https://foundry.diy/reference/variables/#base_branch-fail-fast".to_string(),
        // Legacy always has these two inside a run; a scope without them is a caller's bug.
        other => format!("${other} is referenced but this scope has no value for it."),
    };
    Err(ExprError::new(ExprErrorKind::Variable, message))
}

/// The text a `$node.output[.field]` reference becomes (`nodeOutputRefToken`).
fn node_reference(
    id: &str,
    field: Option<&str>,
    matched: &str,
    scope: &dyn Scope,
    surface: Surface,
) -> Result<String, ExprError> {
    let shell = surface == Surface::Bash;
    let quote_or_file = |value: &str| -> String {
        if value.encode_utf16().count() > NODE_OUTPUT_FILE_THRESHOLD
            && let Some(path) = scope.spill(id, field, value)
        {
            return format!("$(cat {})", shell_quote(&path));
        }
        shell_quote(value)
    };
    let empty = || {
        if shell {
            "''".to_string()
        } else {
            String::new()
        }
    };
    let Some(output) = scope.node(id) else {
        return match field {
            Some(field) => Err(output_ref_error(
                id,
                field,
                Reason::UnknownNode,
                matched,
                None,
                &find_similar(id, &scope.node_ids()),
            )),
            None => Ok(empty()),
        };
    };
    let Some(field) = field else {
        if output.state == NodeState::Failed {
            return Err(ExprError::new(
                ExprErrorKind::OutputRef,
                format!(
                    "'${id}.output' references node '{id}', but it failed ({}), so its output cannot be spliced into this node's prompt/script — a failed producer's stale output is never trusted. Fix the failure, or guard this node with a 'when:' condition that excludes the failed branch.",
                    output.error.as_deref().unwrap_or_default()
                ),
            ));
        }
        return Ok(if shell {
            quote_or_file(&output.output)
        } else {
            output.output.clone()
        });
    };
    match resolve_output_field(output, id, field, matched)? {
        FieldResolution::Empty => Ok(empty()),
        FieldResolution::Value(value @ (Value::Number(_) | Value::Bool(_))) => {
            Ok(canonical_text(&value))
        }
        FieldResolution::Value(value) => {
            let text = canonical_text(&value);
            Ok(if shell { quote_or_file(&text) } else { text })
        }
    }
}

/// The context variable that starts `rest`, the text after a `$`: one of the names, not
/// followed by a name character.
fn context_variable_at(rest: &str) -> Option<&'static str> {
    CONTEXT_VARIABLES.iter().copied().find(|name| {
        rest.strip_prefix(name).is_some_and(|after| {
            !after
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        })
    })
}

/// Whether the raw template names a context variable anywhere, which is what Legacy tests.
fn names_context(template: &str) -> bool {
    template
        .match_indices('$')
        .any(|(at, _)| context_variable_at(&template[at + 1..]).is_some())
}

/// Substitutes a template for one surface.
pub fn substitute(
    template: &str,
    scope: &dyn Scope,
    surface: Surface,
) -> Result<Rendered, ExprError> {
    let prompt = surface == Surface::Prompt;
    let issue_context = scope
        .variable("ISSUE_CONTEXT")
        .filter(|context| !context.is_empty());
    let mut out = String::with_capacity(template.len());
    let names_context = names_context(template);
    let mut copied = 0;
    let mut at = template.find('$');
    while let Some(position) = at {
        let rest = &template[position + 1..];
        let mut replaced: Option<(usize, String)> = None;
        if let Some(name) = ENGINE_VARIABLES
            .iter()
            .find(|name| rest.starts_with(**name))
        {
            replaced = Some((1 + name.len(), engine_variable(name, scope)?));
        } else if prompt {
            if let Some((name, source)) = TEXT_VARIABLES
                .iter()
                .find(|(name, _)| rest.starts_with(name))
            {
                replaced = Some((1 + name.len(), scope.variable(source).unwrap_or_default()));
            } else if let Some((len, name)) = inputs_ref_at(template, position) {
                replaced = Some((len, canonical_text(input_value(name, scope.inputs())?)));
            } else if let Some(name) = context_variable_at(rest) {
                replaced = Some((1 + name.len(), issue_context.clone().unwrap_or_default()));
            }
        }
        if replaced.is_none()
            && let Some(found) = output_ref_at(template, position)
        {
            // `$INPUTS` is not a node: in a script body the reference stays for the
            // environment to answer.
            if found.id != "INPUTS" {
                let matched = &template[position..position + found.len];
                replaced = Some((
                    found.len,
                    node_reference(found.id, found.field, matched, scope, surface)?,
                ));
            }
        }
        let next = match replaced {
            Some((len, value)) => {
                out.push_str(&template[copied..position]);
                out.push_str(&value);
                copied = position + len;
                copied
            }
            None => position + 1,
        };
        at = template[next..].find('$').map(|found| next + found);
    }
    out.push_str(&template[copied..]);
    Ok(Rendered {
        text: out,
        context_substituted: names_context && issue_context.is_some(),
    })
}

/// An agent's prompt: the template substituted, with the issue context appended after a rule
/// when the scope has one and the template did not place it itself.
///
/// Follows `buildPromptWithContext` in `workflow-variables.ts`.
pub fn render_prompt(template: &str, scope: &dyn Scope) -> Result<String, ExprError> {
    let rendered = substitute(template, scope, Surface::Prompt)?;
    match scope
        .variable("ISSUE_CONTEXT")
        .filter(|context| !context.is_empty())
    {
        Some(context) if !rendered.context_substituted => {
            Ok(format!("{}\n\n---\n\n{context}", rendered.text))
        }
        _ => Ok(rendered.text),
    }
}

/// Refuses indexing, wildcards and optional chaining after a `$node.output.field` reference,
/// which the grammar does not have.
///
/// Follows `assertSupportedOutputRefs` in `output-ref.ts`.
pub fn assert_supported_output_refs(text: &str) -> Result<(), ExprError> {
    let bytes = text.as_bytes();
    let mut at = 0;
    while let Some(found) = text[at..].find('$') {
        let position = at + found;
        let prior = text[position..]
            .strip_prefix("$LOOP_PREV.")
            .and_then(|rest| {
                let id = id_len(rest.as_bytes());
                let after = rest.get(id..)?.strip_prefix(".output")?;
                let path = after
                    .strip_prefix('.')
                    .map_or(0, |fields| path_len(fields.as_bytes()));
                (id > 0).then(|| {
                    (
                        "$LOOP_PREV.".len()
                            + id
                            + ".output".len()
                            + if path > 0 { 1 + path } else { 0 },
                        path > 0,
                    )
                })
            });
        let (len, has_field, is_inputs) = match (output_ref_at(text, position), prior) {
            (Some(found), _) => (found.len, found.field.is_some(), found.id == "INPUTS"),
            (None, Some((len, has_field))) => (len, has_field, false),
            (None, None) => {
                at = position + 1;
                continue;
            }
        };
        let end = position + len;
        at = end;
        if is_inputs || !has_field {
            continue;
        }
        let continues = match bytes.get(end) {
            Some(b'.') => bytes.get(end + 1).is_some_and(|b| {
                b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'*' | b'[')
            }),
            Some(b'[') => true,
            Some(b'?') => bytes.get(end + 1) == Some(&b'.'),
            _ => false,
        };
        if continues {
            let reference = text[position..]
                .split(is_js_whitespace)
                .next()
                .unwrap_or_default();
            return Err(ExprError::new(
                ExprErrorKind::Unsupported,
                format!(
                    "Unsupported output reference '{reference}': use '$node.output[.a.b]' or '$LOOP_PREV.node.output[.a.b]' with object-field dots only; indexing, wildcards, and expressions are unsupported."
                ),
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::{MapScope, NodeOutput};
    use serde_json::json;

    fn scope() -> MapScope {
        let mut scope = MapScope::default();
        scope
            .inputs
            .insert("item".to_string(), json!("Fix the it's bug"));
        scope.inputs.insert("land_on".to_string(), json!(""));
        scope
            .inputs
            .insert("list".to_string(), json!(["a", {"b": 1.0}]));
        scope.inputs.insert("n".to_string(), json!(null));
        scope
            .nodes
            .push(("base".to_string(), NodeOutput::completed("abc123")));
        scope.nodes.push((
            "limit".to_string(),
            NodeOutput::completed(
                r#"{"state":"it's ok","count":2,"deep":{"k":[1,2]},"flag":true}"#,
            ),
        ));
        scope.nodes.push((
            "idle".to_string(),
            NodeOutput::without_output(NodeState::Skipped),
        ));
        scope
            .nodes
            .push(("bad".to_string(), NodeOutput::failed("exit 1")));
        for (name, value) in [
            ("WORKFLOW_ID", "run-1"),
            ("ARTIFACTS_DIR", "/runs/run-1/artifacts"),
            ("PACK_DIR", "/packs/software"),
            ("NODE_SCRATCH_DIR", "/runs/run-1/scratch/n"),
            ("BASE_BRANCH", "main"),
        ] {
            scope.variables.insert(name.to_string(), value.to_string());
        }
        scope
    }

    fn text(template: &str, surface: Surface) -> Result<String, ExprError> {
        substitute(template, &scope(), surface).map(|rendered| rendered.text)
    }

    #[test]
    fn a_prompt_gets_inputs_variables_and_outputs() {
        assert_eq!(
            text(
                "Item: $INPUTS.item\nBase $base.output in $PACK_DIR/policy, run $WORKFLOW_ID.",
                Surface::Prompt
            ),
            Ok(
                "Item: Fix the it's bug\nBase abc123 in /packs/software/policy, run run-1."
                    .to_string()
            )
        );
        assert_eq!(
            text("$INPUTS.list|$INPUTS.n|$INPUTS.land_on|", Surface::Prompt),
            Ok("[\"a\",{\"b\":1}]|null||".to_string())
        );
        assert_eq!(
            text(
                "$limit.output.state $limit.output.count $limit.output.deep $limit.output.deep.k",
                Surface::Prompt
            ),
            Ok("it's ok 2 {\"k\":[1,2]} [1,2]".to_string())
        );
    }

    #[test]
    fn unknown_variables_stay_and_inserted_text_is_not_read_again() {
        assert_eq!(
            text("$HOME/x $FOUNDRY_HOME $1 $$ $", Surface::Prompt),
            Ok("$HOME/x $FOUNDRY_HOME $1 $$ $".to_string())
        );
        let mut scope = scope();
        scope
            .inputs
            .insert("item".to_string(), json!("$base.output and $INPUTS.item"));
        assert_eq!(
            substitute("$INPUTS.item", &scope, Surface::Prompt).map(|r| r.text),
            Ok("$base.output and $INPUTS.item".to_string())
        );
        assert_eq!(
            text("$WORKFLOW_IDx $base.outputs", Surface::Prompt),
            Ok("run-1x abc123s".to_string())
        );
        assert_eq!(text("$DOCS_DIR", Surface::Prompt), Ok("docs/".to_string()));
    }

    #[test]
    fn a_bash_body_keeps_inputs_and_quotes_outputs() {
        assert_eq!(
            text("onto=\"${INPUTS_LAND_ON:-}\"; echo $INPUTS.item $base.output $limit.output.state $limit.output.count $limit.output.flag $BASE_BRANCH $idle.output $nope.output $USER_MESSAGE", Surface::Bash),
            Ok("onto=\"${INPUTS_LAND_ON:-}\"; echo $INPUTS.item 'abc123' 'it'\\''s ok' 2 true main '' '' $USER_MESSAGE".to_string())
        );
        assert_eq!(
            text("const b = '$base.output'; // $INPUTS.item", Surface::Script),
            Ok("const b = 'abc123'; // $INPUTS.item".to_string())
        );
    }

    #[test]
    fn missing_things_fail_with_foundrys_messages() {
        assert_eq!(
            text("$INPUTS.itm", Surface::Prompt).unwrap_err().message,
            "Unknown input '$INPUTS.itm'. Did you mean $INPUTS.item?"
        );
        assert_eq!(
            text("$bad.output", Surface::Prompt).unwrap_err().message,
            "'$bad.output' references node 'bad', but it failed (exit 1), so its output cannot be spliced into this node's prompt/script — a failed producer's stale output is never trusted. Fix the failure, or guard this node with a 'when:' condition that excludes the failed branch."
        );
        assert_eq!(
            text("$STATE_DIR", Surface::Prompt).unwrap_err().kind,
            ExprErrorKind::Variable
        );
        assert_eq!(text("$nope.output", Surface::Prompt), Ok(String::new()));
        assert!(text("$nope.output.x", Surface::Prompt).unwrap_err().message.starts_with("'$nope.output.x' references node 'nope', but no node with that id has produced output"));
    }

    #[test]
    fn issue_context_is_placed_or_appended() {
        let mut scope = scope();
        scope
            .variables
            .insert("ISSUE_CONTEXT".to_string(), "the issue".to_string());
        assert_eq!(
            render_prompt("Read: $CONTEXT.", &scope),
            Ok("Read: the issue.".to_string())
        );
        assert_eq!(
            render_prompt("Do it. $CONTEXTUAL", &scope),
            Ok("Do it. $CONTEXTUAL\n\n---\n\nthe issue".to_string())
        );
        assert_eq!(
            render_prompt("Read: $ISSUE_CONTEXT", &self::scope()),
            Ok("Read: ".to_string())
        );
    }

    #[test]
    fn unsupported_reference_syntax_is_named() {
        assert!(assert_supported_output_refs("$a.output.b and $a.output and $a.output.b.").is_ok());
        assert!(assert_supported_output_refs("$a.output[0]").is_ok());
        let error = assert_supported_output_refs("x $a.output.b[0].c y").unwrap_err();
        assert_eq!(
            error.message,
            "Unsupported output reference '$a.output.b[0].c': use '$node.output[.a.b]' or '$LOOP_PREV.node.output[.a.b]' with object-field dots only; indexing, wildcards, and expressions are unsupported."
        );
        assert!(assert_supported_output_refs("$a.output.b?.c").is_err());
        assert!(assert_supported_output_refs("$a.output.b.*").is_err());
    }

    #[test]
    fn a_long_output_spills_to_a_file_in_a_shell_body() {
        struct Spilling(MapScope);
        impl Scope for Spilling {
            fn inputs(&self) -> &serde_json::Map<String, Value> {
                self.0.inputs()
            }
            fn node(&self, id: &str) -> Option<&NodeOutput> {
                self.0.node(id)
            }
            fn node_ids(&self) -> Vec<String> {
                self.0.node_ids()
            }
            fn variable(&self, name: &str) -> Option<String> {
                self.0.variable(name)
            }
            fn spill(&self, node: &str, _field: Option<&str>, _value: &str) -> Option<String> {
                Some(format!("/spills/{node}.nodeoutput"))
            }
        }
        let mut scope = scope();
        scope
            .nodes
            .push(("big".to_string(), NodeOutput::completed("x".repeat(40_000))));
        let scope = Spilling(scope);
        assert_eq!(
            substitute("cat <<< $big.output", &scope, Surface::Bash).map(|r| r.text),
            Ok("cat <<< $(cat '/spills/big.nodeoutput')".to_string())
        );
        assert_eq!(
            substitute("$base.output", &scope, Surface::Bash).map(|r| r.text),
            Ok("'abc123'".to_string())
        );
    }
}
