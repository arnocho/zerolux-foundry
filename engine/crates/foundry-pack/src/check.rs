//! Validation of a loaded pack: what would make a run fail or a stage never start, found
//! before anything runs.

use std::collections::{HashMap, HashSet};

use serde::Serialize;

use crate::model::{Binding, InputSource, NodeKind, Pack, Trigger, Workflow};

/// How serious a finding is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The pack cannot run as written.
    Error,
    /// The pack runs, and something in it deserves a look.
    Warning,
}

/// One thing `check` found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Finding {
    /// How serious it is.
    pub severity: Severity,
    /// A stable name for the kind of finding (`unknown-workflow`, `unbounded-loop`).
    pub code: &'static str,
    /// Where it is: a workflow, a node or a binding.
    pub place: String,
    /// What is wrong.
    pub message: String,
}

fn error(code: &'static str, place: impl Into<String>, message: impl Into<String>) -> Finding {
    Finding {
        severity: Severity::Error,
        code,
        place: place.into(),
        message: message.into(),
    }
}

/// The code of a problem found while a workflow's DAG was built.
fn problem_code(problem: &str) -> &'static str {
    if problem.contains("depends_on unknown node") {
        "unknown-dependency"
    } else if problem.contains("Cycle detected") || problem.contains("include cycle") {
        "cycle"
    } else if problem.contains("was not found") {
        "missing-file"
    } else if problem.contains("unsupported condition syntax")
        || problem.contains("Unsupported output reference")
    {
        "expression"
    } else {
        "workflow"
    }
}

/// Checks a loaded pack. Errors must be fixed before the pack runs; warnings are reported.
pub fn check(pack: &Pack) -> Vec<Finding> {
    let mut findings = Vec::new();
    for workflow in &pack.workflows {
        for problem in &workflow.problems {
            findings.push(error(
                problem_code(problem),
                format!("workflow {}", workflow.name),
                problem.clone(),
            ));
        }
        for node in &workflow.nodes {
            let place = format!("workflow {} node {}", workflow.name, node.id);
            if let Some(schema) = &node.output_format
                && let Err(problem) = jsonschema::meta::validate(schema)
            {
                findings.push(error(
                    "invalid-schema",
                    place.clone(),
                    format!(
                        "Node '{}' declares an output_format that cannot be compiled: {problem}",
                        node.id
                    ),
                ));
            }
            if let NodeKind::ComposeFanOut { include, .. } = &node.kind
                && pack.workflow(include).is_none()
            {
                findings.push(error(
                    "unknown-workflow",
                    place,
                    format!(
                        "Node '{}' fans out over '{include}', which the pack does not have",
                        node.id
                    ),
                ));
            }
        }
        for input in workflow.inputs.iter().flatten() {
            if let Some(source) = &input.result_of
                && pack.workflow(source).is_none()
            {
                findings.push(error(
                    "unknown-workflow",
                    format!("workflow {} input {}", workflow.name, input.name),
                    format!(
                        "input '{}' reads the result of '{source}', which the pack does not have",
                        input.name
                    ),
                ));
            }
        }
    }
    for binding in &pack.bindings {
        check_binding(pack, binding, &mut findings);
    }
    findings.extend(unbounded_loops(pack));
    findings
}

fn check_binding(pack: &Pack, binding: &Binding, findings: &mut Vec<Finding>) {
    let place = format!("binding {}", binding.id);
    let unknown = |workflow: &str, role: &str| {
        error(
            "unknown-workflow",
            place.clone(),
            format!(
                "binding '{}' {role} workflow '{workflow}', which the pack does not have",
                binding.id
            ),
        )
    };
    let target = pack.workflow(&binding.workflow);
    if target.is_none() {
        findings.push(unknown(&binding.workflow, "starts"));
    }
    if let Some(reset) = binding
        .limit
        .as_ref()
        .and_then(|limit| limit.reset_on.as_ref())
        && pack.workflow(reset).is_none()
    {
        findings.push(unknown(reset, "resets its limit on"));
    }
    let source: Option<&Workflow> = match binding.from_workflow() {
        Some(name) => {
            let source = pack.workflow(name);
            if source.is_none() {
                findings.push(unknown(name, "is triggered by"));
            }
            source
        }
        None => None,
    };
    match (&binding.trigger, source) {
        (Trigger::RunEnded { outcomes, .. }, Some(source)) => {
            if let Some(declared) = source
                .declared_outcome()
                .filter(|declared| declared.is_enum)
            {
                for outcome in outcomes
                    .iter()
                    .filter(|outcome| !declared.values.contains(outcome))
                {
                    findings.push(error(
                        "unknown-outcome",
                        place.clone(),
                        format!(
                            "binding '{}' waits for outcome '{outcome}' of '{}', which it cannot return (it returns: {})",
                            binding.id,
                            source.name,
                            declared.values.join(", ")
                        ),
                    ));
                }
            }
        }
        (Trigger::AsksSettled { options, .. }, Some(source)) => {
            let returns = source.returns.as_ref();
            if returns.is_none_or(|returns| returns.asks.is_none()) {
                findings.push(error(
                    "unknown-outcome",
                    place.clone(),
                    format!("binding '{}' waits for the asks of '{}', which leaves none (it declares no returns.asks)", binding.id, source.name),
                ));
            }
            let declared: Vec<&str> = returns
                .and_then(|returns| returns.options.as_ref())
                .map(|list| list.iter().map(|o| o.id.as_str()).collect())
                .unwrap_or_default();
            for option in options
                .iter()
                .filter(|option| *option != "other" && !declared.contains(&option.as_str()))
            {
                findings.push(error(
                    "unknown-outcome",
                    place.clone(),
                    format!(
                        "binding '{}' waits for option '{option}' of '{}', which it does not offer (it offers: {})",
                        binding.id,
                        source.name,
                        if declared.is_empty() { "none declared".to_string() } else { declared.join(", ") }
                    ),
                ));
            }
        }
        _ => {}
    }
    let Some(target) = target else { return };
    // A start may also set a pack setting: Legacy lays a start's inputs over the settings.
    let accepts = |workflow: &Workflow, name: &str| {
        workflow.inputs.is_none() || workflow.input(name).is_some() || pack.setting(name).is_some()
    };
    for (name, origin) in &binding.inputs {
        if !accepts(target, name) {
            findings.push(error(
                "undeclared-input",
                place.clone(),
                format!(
                    "binding '{}' maps input '{name}', which workflow '{}' does not declare",
                    binding.id, target.name
                ),
            ));
        }
        if let (InputSource::Input(read), Some(source)) = (origin, source)
            && !accepts(source, read)
        {
            findings.push(error(
                    "undeclared-input",
                    place.clone(),
                    format!("binding '{}' input '{name}' reads input '{read}' of '{}', which it does not declare", binding.id, source.name),
                ));
        }
    }
    for input in target
        .inputs
        .iter()
        .flatten()
        .filter(|input| input.required && input.default.is_none())
        // The engine fills these itself: from the item's latest result, from the pack's settings.
        .filter(|input| input.result_of.is_none() && pack.setting(&input.name).is_none())
    {
        if !binding.inputs.iter().any(|(name, _)| *name == input.name) {
            findings.push(error(
                "missing-input",
                place.clone(),
                format!(
                    "binding '{}' starts '{}' without its required input '{}'",
                    binding.id, target.name, input.name
                ),
            ));
        }
    }
}

/// Strongly connected components of a directed graph over `0..count` (Tarjan), as a component
/// number per node.
fn components(count: usize, edges: &[(usize, usize)]) -> Vec<usize> {
    struct State<'a> {
        edges: &'a [(usize, usize)],
        index: Vec<Option<usize>>,
        low: Vec<usize>,
        on_stack: Vec<bool>,
        stack: Vec<usize>,
        next: usize,
        component: Vec<usize>,
        found: usize,
    }
    fn visit(state: &mut State, node: usize) {
        state.index[node] = Some(state.next);
        state.low[node] = state.next;
        state.next += 1;
        state.stack.push(node);
        state.on_stack[node] = true;
        for (_, to) in state
            .edges
            .iter()
            .filter(|(from, _)| *from == node)
            .copied()
            .collect::<Vec<_>>()
        {
            match state.index[to] {
                None => {
                    visit(state, to);
                    state.low[node] = state.low[node].min(state.low[to]);
                }
                Some(index) if state.on_stack[to] => state.low[node] = state.low[node].min(index),
                Some(_) => {}
            }
        }
        if Some(state.low[node]) == state.index[node] {
            while let Some(member) = state.stack.pop() {
                state.on_stack[member] = false;
                state.component[member] = state.found;
                if member == node {
                    break;
                }
            }
            state.found += 1;
        }
    }
    let mut state = State {
        edges,
        index: vec![None; count],
        low: vec![0; count],
        on_stack: vec![false; count],
        stack: Vec::new(),
        next: 0,
        component: vec![0; count],
        found: 0,
    };
    for node in 0..count {
        if state.index[node].is_none() {
            visit(&mut state, node);
        }
    }
    state.component
}

/// Loops between stages that no limit bounds.
///
/// Bindings triggered by settled asks are set aside: an operator stands in each of those
/// loops. Then, until nothing changes: the stage graph is cut into strongly connected
/// components, and a binding with a `limit` is removed when its `reset_on` stage is absent or
/// outside the binding's own component, because nothing inside the loop can then refill the
/// limit. Whatever cycle is left can turn for ever.
fn unbounded_loops(pack: &Pack) -> Vec<Finding> {
    let index: HashMap<&str, usize> = pack
        .workflows
        .iter()
        .enumerate()
        .map(|(i, w)| (w.name.as_str(), i))
        .collect();
    let stage = |name: &str| {
        pack.workflow(name)
            .and_then(|w| index.get(w.name.as_str()).copied())
    };
    let mut edges: Vec<(&Binding, usize, usize)> = pack
        .bindings
        .iter()
        .filter_map(|binding| match &binding.trigger {
            Trigger::RunEnded { workflow, .. } => {
                Some((binding, stage(workflow)?, stage(&binding.workflow)?))
            }
            _ => None,
        })
        .collect();
    loop {
        let pairs: Vec<(usize, usize)> = edges.iter().map(|(_, from, to)| (*from, *to)).collect();
        let component = components(pack.workflows.len(), &pairs);
        let before = edges.len();
        edges.retain(|(binding, from, to)| {
            let Some(limit) = &binding.limit else {
                return true;
            };
            if component[*from] != component[*to] {
                return true;
            }
            // A limit bounds the loop only when the stage that refills it is outside the loop.
            limit
                .reset_on
                .as_deref()
                .and_then(stage)
                .is_some_and(|reset| component[reset] == component[*from])
        });
        if edges.len() == before {
            let mut findings = Vec::new();
            let mut seen = HashSet::new();
            for (_, from, _) in &edges {
                let id = component[*from];
                let inside: Vec<&(&Binding, usize, usize)> = edges
                    .iter()
                    .filter(|(_, a, b)| component[*a] == id && component[*b] == id)
                    .collect();
                if inside.is_empty() || !seen.insert(id) {
                    continue;
                }
                let stages: Vec<&str> = pack
                    .workflows
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| {
                        component[*i] == id && inside.iter().any(|(_, a, b)| a == i || b == i)
                    })
                    .map(|(_, w)| w.name.as_str())
                    .collect();
                let names: Vec<String> = inside
                    .iter()
                    .map(|(binding, _, _)| match &binding.trigger {
                        Trigger::RunEnded {
                            linked: Some(_), ..
                        } => format!("{} (starts on linked items)", binding.id),
                        _ => binding.id.clone(),
                    })
                    .collect();
                findings.push(Finding {
                    severity: Severity::Warning,
                    code: "unbounded-loop",
                    place: format!("stages {}", stages.join(", ")),
                    message: format!(
                        "stages {} can start each other again and again and no limit bounds the loop: bindings {}",
                        stages.join(", "),
                        names.join(", ")
                    ),
                });
            }
            return findings;
        }
    }
}
