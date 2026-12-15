use serde_json::Value;

use super::output::{Reason, output_ref_error};
use super::scan::{field_len, find_similar, id_len, path_len};
use super::template::assert_supported_output_refs;
use super::{
    ExprError, ExprErrorKind, FieldResolution, NodeState, Scope, input_value, resolve_output_field,
};
use crate::json::{canonical_text, is_js_whitespace, js_trim, parse_float};

/// A comparison operator of a condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Operator {
    /// `==`
    Eq,
    /// `!=`
    Ne,
    /// `<=`
    Le,
    /// `>=`
    Ge,
    /// `<`
    Lt,
    /// `>`
    Gt,
}

/// What the left side of a comparison reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AtomRef {
    /// `$INPUTS.<name>`
    Input(String),
    /// `$node.output`, `$node.output.a.b`, or the shorthand `$node.field`.
    Node {
        /// The node id.
        id: String,
        /// The dotted field path; none reads the whole output.
        field: Option<String>,
    },
}

/// One comparison.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Atom {
    /// The left side.
    pub reference: AtomRef,
    /// The operator.
    pub operator: Operator,
    /// The right side, as text.
    pub expected: String,
}

/// The result of evaluating a condition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Condition {
    /// Whether the node runs.
    pub result: bool,
    /// Whether the text was a condition at all. An unparseable condition is false, as in Legacy,
    /// and the loader's check reports it before any run.
    pub parsed: bool,
}

/// `splitOutsideQuotes`: splits on `sep` outside single quotes and trims each part.
fn split_outside_quotes<'a>(expr: &'a str, sep: &str) -> Vec<&'a str> {
    let mut parts = Vec::new();
    let mut in_quote = false;
    let mut start = 0;
    let mut at = 0;
    while at < expr.len() {
        if expr[at..].starts_with('\'') {
            in_quote = !in_quote;
            at += 1;
        } else if !in_quote && expr[at..].starts_with(sep) {
            parts.push(js_trim(&expr[start..at]));
            at += sep.len();
            start = at;
        } else {
            at += expr[at..].chars().next().map_or(1, char::len_utf8);
        }
    }
    parts.push(js_trim(&expr[start..]));
    parts
}

fn atoms_of(expr: &str) -> Vec<&str> {
    split_outside_quotes(js_trim(expr), "||")
        .into_iter()
        .flat_map(|clause| split_outside_quotes(clause, "&&"))
        .collect()
}

/// Parses a condition into its `||` clauses of `&&` comparisons, or `None` when it is not one.
pub fn parse_condition(expr: &str) -> Option<Vec<Vec<Atom>>> {
    split_outside_quotes(js_trim(expr), "||")
        .into_iter()
        .map(|clause| {
            split_outside_quotes(clause, "&&")
                .into_iter()
                .map(parse_atom)
                .collect::<Option<Vec<_>>>()
        })
        .collect()
}

fn skip_space(text: &str) -> &str {
    text.trim_start_matches(is_js_whitespace)
}

/// The operator and literal after the reference: `\s*(op)\s*(?:'([^']*)'|(number|true|false))$`.
fn parse_tail(rest: &str) -> Option<(Operator, String)> {
    let rest = skip_space(rest);
    let (operator, rest) = [
        ("==", Operator::Eq),
        ("!=", Operator::Ne),
        ("<=", Operator::Le),
        (">=", Operator::Ge),
        ("<", Operator::Lt),
        (">", Operator::Gt),
    ]
    .into_iter()
    .find_map(|(text, operator)| rest.strip_prefix(text).map(|rest| (operator, rest)))?;
    let rest = skip_space(rest);
    let expected = if let Some(quoted) = rest.strip_prefix('\'') {
        let inner = quoted.strip_suffix('\'')?;
        if inner.contains('\'') {
            return None;
        }
        inner.to_string()
    } else if rest == "true" || rest == "false" || is_number_literal(rest) {
        rest.to_string()
    } else {
        return None;
    };
    let comparable =
        matches!(operator, Operator::Eq | Operator::Ne) || parse_float(&expected).is_finite();
    comparable.then_some((operator, expected))
}

/// `-?\d+(?:\.\d+)?`
fn is_number_literal(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = match digits.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (digits, None),
    };
    let all_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    all_digits(whole) && fraction.is_none_or(all_digits)
}

fn parse_atom(text: &str) -> Option<Atom> {
    let text = js_trim(text);
    if let Some(rest) = text.strip_prefix("$INPUTS.") {
        let name = id_len(rest.as_bytes());
        if name > 0
            && let Some((operator, expected)) = parse_tail(&rest[name..])
        {
            return Some(Atom {
                reference: AtomRef::Input(rest[..name].to_string()),
                operator,
                expected,
            });
        }
    }
    let rest = text.strip_prefix('$')?;
    let id = id_len(rest.as_bytes());
    if id == 0 || rest.as_bytes().get(id) != Some(&b'.') {
        return None;
    }
    let after_id = &rest[id + 1..];
    let first = field_len(after_id.as_bytes());
    if first == 0 {
        return None;
    }
    let mut end = first;
    let mut second = None;
    if after_id.as_bytes().get(first) == Some(&b'.') {
        let path = path_len(&after_id.as_bytes()[first + 1..]);
        if path > 0 {
            second = Some(&after_id[first + 1..first + 1 + path]);
            end = first + 1 + path;
        }
    }
    let (operator, expected) = parse_tail(&after_id[end..])?;
    let node_id = &rest[..id];
    if node_id == "INPUTS" || node_id == "LOOP_PREV" {
        return None;
    }
    let field = if &after_id[..first] == "output" {
        second.map(str::to_string)
    } else if second.is_some() {
        return None;
    } else {
        Some(after_id[..first].to_string())
    };
    Some(Atom {
        reference: AtomRef::Node {
            id: node_id.to_string(),
            field,
        },
        operator,
        expected,
    })
}

/// A `$node.a.b` shorthand with more than one segment, which Legacy refuses by name
/// (`findUnsupportedNestedWhenRef`).
fn nested_shorthand(expr: &str) -> Option<&str> {
    for atom in atoms_of(expr) {
        let leading = atom.len() - skip_space(atom).len();
        let Some(rest) = atom[leading..].strip_prefix('$') else {
            continue;
        };
        let id = id_len(rest.as_bytes());
        if id == 0 || rest.as_bytes().get(id) != Some(&b'.') {
            continue;
        }
        let first = field_len(&rest.as_bytes()[id + 1..]);
        if first == 0 {
            continue;
        }
        let mut end = id + 1 + first;
        let mut segments = 0;
        while rest.as_bytes().get(end) == Some(&b'.') {
            let next = field_len(&rest.as_bytes()[end + 1..]);
            if next == 0 {
                break;
            }
            end += 1 + next;
            segments += 1;
        }
        if segments == 0 {
            continue;
        }
        let node_id = &rest[..id];
        if node_id == "INPUTS"
            || node_id == "LOOP_PREV"
            || &rest[id + 1..id + 1 + first] == "output"
        {
            continue;
        }
        return Some(&atom[leading..leading + 1 + end]);
    }
    None
}

/// Checks a condition's references the way the evaluator does before parsing it: unsupported
/// path syntax and nested shorthand are errors, not a false condition.
pub(crate) fn assert_supported(expr: &str) -> Result<(), ExprError> {
    let trimmed = js_trim(expr);
    for atom in atoms_of(trimmed) {
        let unquoted = atom.find('\'').map_or(atom, |quote| &atom[..quote]);
        assert_supported_output_refs(unquoted)?;
    }
    if let Some(reference) = nested_shorthand(trimmed) {
        return Err(ExprError::new(
            ExprErrorKind::Unsupported,
            format!(
                "Reference '{reference}' uses nested shorthand; use canonical '.output' spelling for nested paths."
            ),
        ));
    }
    Ok(())
}

fn scalar_text(value: &Value, reference: &str, what: &str) -> Result<String, ExprError> {
    let actual = match value {
        Value::Array(_) => "array",
        Value::Object(_) => "object",
        other => return Ok(canonical_text(other)),
    };
    Err(ExprError::new(
        ExprErrorKind::OutputRef,
        format!(
            "Condition reference '{reference}' resolved to an {actual}. A 'when:' {what} must be a string, number, boolean, or null; emit a scalar routing field or inspect structured data in a script node."
        ),
    ))
}

fn resolve(reference: &AtomRef, scope: &dyn Scope) -> Result<String, ExprError> {
    let (id, field) = match reference {
        AtomRef::Input(name) => {
            let value = input_value(name, scope.inputs())?;
            return scalar_text(value, &format!("$INPUTS.{name}"), "input");
        }
        AtomRef::Node { id, field } => (id, field),
    };
    let text = match field {
        Some(field) => format!("${id}.output.{field}"),
        None => format!("${id}.output"),
    };
    let Some(output) = scope.node(id) else {
        return match field {
            Some(field) => Err(output_ref_error(
                id,
                field,
                Reason::UnknownNode,
                &text,
                None,
                &find_similar(id, &scope.node_ids()),
            )),
            None => Ok(String::new()),
        };
    };
    let Some(field) = field else {
        if output.state == NodeState::Failed {
            return Err(ExprError::new(
                ExprErrorKind::OutputRef,
                format!(
                    "'${id}.output' references node '{id}', but it failed ({}), so its output cannot be trusted in a 'when:' condition. A failed producer's stale output is never evaluated — branch on a different node's output instead.",
                    output.error.as_deref().unwrap_or_default()
                ),
            ));
        }
        return Ok(output.output.clone());
    };
    match resolve_output_field(output, id, field, &text)? {
        FieldResolution::Empty => Ok(String::new()),
        FieldResolution::Value(value) => scalar_text(&value, &text, "field"),
    }
}

fn holds(atom: &Atom, scope: &dyn Scope) -> Result<bool, ExprError> {
    let actual = resolve(&atom.reference, scope)?;
    Ok(match atom.operator {
        Operator::Eq => actual == atom.expected,
        Operator::Ne => actual != atom.expected,
        operator => {
            let (left, right) = (parse_float(&actual), parse_float(&atom.expected));
            if !left.is_finite() {
                return Ok(false);
            }
            match operator {
                Operator::Lt => left < right,
                Operator::Gt => left > right,
                Operator::Le => left <= right,
                _ => left >= right,
            }
        }
    })
}

/// Evaluates a `when:` condition.
///
/// An unparseable condition is `{ result: false, parsed: false }`. A reference that cannot be
/// read (an unknown input, a field of a node that did not run) is an error: the engine fails
/// the node with that message instead of guessing a branch.
pub fn evaluate_condition(expr: &str, scope: &dyn Scope) -> Result<Condition, ExprError> {
    assert_supported(expr)?;
    let Some(clauses) = parse_condition(expr) else {
        return Ok(Condition {
            result: false,
            parsed: false,
        });
    };
    for clause in &clauses {
        let mut all = true;
        for atom in clause {
            if !holds(atom, scope)? {
                all = false;
                break;
            }
        }
        if all {
            return Ok(Condition {
                result: true,
                parsed: true,
            });
        }
    }
    Ok(Condition {
        result: false,
        parsed: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expr::{MapScope, NodeOutput};
    use serde_json::json;

    fn scope() -> MapScope {
        let mut scope = MapScope::default();
        scope.inputs.insert("shadows".to_string(), json!("on"));
        scope.inputs.insert("count".to_string(), json!(3));
        scope.inputs.insert("list".to_string(), json!([1]));
        scope.nodes.push((
            "limit".to_string(),
            NodeOutput::completed(r#"{"state":"used_up","asks":2,"deep":{"x":"y"}}"#),
        ));
        scope.nodes.push((
            "given".to_string(),
            NodeOutput::completed(r#"{"step":"edit"}"#),
        ));
        scope
            .nodes
            .push(("text".to_string(), NodeOutput::completed("yes")));
        scope
            .nodes
            .push(("bad".to_string(), NodeOutput::failed("boom")));
        scope.nodes.push((
            "idle".to_string(),
            NodeOutput::without_output(NodeState::Skipped),
        ));
        scope
    }

    fn eval(expr: &str) -> Result<Condition, ExprError> {
        evaluate_condition(expr, &scope())
    }

    const YES: Condition = Condition {
        result: true,
        parsed: true,
    };
    const NO: Condition = Condition {
        result: false,
        parsed: true,
    };

    #[test]
    fn the_packs_conditions_evaluate() {
        assert_eq!(eval("$limit.output.state == 'used_up'"), Ok(YES));
        assert_eq!(eval("$INPUTS.shadows == 'on'"), Ok(YES));
        assert_eq!(
            eval("$given.output.step == 'fresh' || $given.output.step == 'edit'"),
            Ok(YES)
        );
        assert_eq!(
            eval("$limit.output.asks > 0 && $INPUTS.shadows == 'on'"),
            Ok(YES)
        );
        assert_eq!(eval("$given.output.step != 'off'"), Ok(YES));
        assert_eq!(
            eval("$limit.output.asks > 5 || $INPUTS.shadows == 'off'"),
            Ok(NO)
        );
    }

    #[test]
    fn and_binds_tighter_than_or_and_quotes_protect_separators() {
        assert_eq!(
            eval("$INPUTS.shadows == 'off' && $text.output == 'yes' || $text.output == 'yes'"),
            Ok(YES)
        );
        assert_eq!(eval("$text.output == 'a || b'"), Ok(NO));
        assert_eq!(eval("$text.output != 'a && b'"), Ok(YES));
    }

    #[test]
    fn shorthand_whole_output_and_numbers() {
        assert_eq!(eval("$limit.state == 'used_up'"), Ok(YES));
        assert_eq!(eval("$text.output == 'yes'"), Ok(YES));
        assert_eq!(eval("$INPUTS.count >= 3"), Ok(YES));
        assert_eq!(eval("$INPUTS.count < 3.5"), Ok(YES));
        assert_eq!(eval("$INPUTS.count == 3"), Ok(YES));
        assert_eq!(eval("$INPUTS.shadows > 1"), Ok(NO));
        assert_eq!(eval("$limit.output.deep.x == 'y'"), Ok(YES));
        assert_eq!(eval("$missing.output == ''"), Ok(YES));
    }

    #[test]
    fn what_is_not_a_condition_is_false_and_unparsed() {
        let unparsed = Condition {
            result: false,
            parsed: false,
        };
        assert_eq!(eval("$limit.output.state"), Ok(unparsed));
        assert_eq!(eval("$INPUTS.a.b == 'x'"), Ok(unparsed));
        assert_eq!(eval("$limit.output.asks > 'many'"), Ok(unparsed));
        assert_eq!(eval("($text.output == 'yes')"), Ok(unparsed));
        assert_eq!(eval("$text.output == \"yes\""), Ok(unparsed));
        assert!(parse_condition("$a.output.b == 'c' && $INPUTS.d != 'e'").is_some());
    }

    // Messages from `condition-evaluator.ts` and `output-ref.ts`.
    #[test]
    fn unreadable_references_are_errors() {
        assert_eq!(
            eval("$INPUTS.shadow == 'on'").unwrap_err().message,
            "Unknown input '$INPUTS.shadow'. Did you mean $INPUTS.shadows?"
        );
        assert_eq!(
            eval("$INPUTS.list == 'x'").unwrap_err().message,
            "Condition reference '$INPUTS.list' resolved to an array. A 'when:' input must be a string, number, boolean, or null; emit a scalar routing field or inspect structured data in a script node."
        );
        assert_eq!(
            eval("$bad.output == 'x'").unwrap_err().message,
            "'$bad.output' references node 'bad', but it failed (boom), so its output cannot be trusted in a 'when:' condition. A failed producer's stale output is never evaluated — branch on a different node's output instead."
        );
        assert_eq!(
            eval("$idle.output.x == 'y'").unwrap_err().message,
            "'$idle.output.x' references field 'x', but node 'idle' did not run (skipped or pending), so it has no output to read. Guard this reference with a 'when:' condition, or fix the dependency."
        );
        assert_eq!(
            eval("$limt.output.state == 'x'").unwrap_err().message,
            "'$limt.output.state' references node 'limt', but no node with that id has produced output at this point — the id is either unknown (a typo) or belongs to a node that has not run before this reference. Did you mean: 'limit'? Fix the id, or ensure 'limt' runs first (e.g. add it to depends_on)."
        );
        assert_eq!(
            eval("$limit.deep.x == 'y'").unwrap_err().message,
            "Reference '$limit.deep.x' uses nested shorthand; use canonical '.output' spelling for nested paths."
        );
        assert_eq!(
            eval("$limit.output.deep[0] == 'y'").unwrap_err().message,
            "Unsupported output reference '$limit.output.deep[0]': use '$node.output[.a.b]' or '$LOOP_PREV.node.output[.a.b]' with object-field dots only; indexing, wildcards, and expressions are unsupported."
        );
    }
}
