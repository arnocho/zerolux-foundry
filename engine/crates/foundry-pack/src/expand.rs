use std::collections::{BTreeSet, HashMap, HashSet};

use serde_json::{Map, Value};

use crate::asks::add_asks_schema;
use crate::expr::scan::{
    input_refs, output_refs, rename_output_refs, rename_when_refs, replace_input_refs,
    whole_inputs_ref, whole_output_ref,
};
use crate::expr::{AtomRef, assert_supported_output_refs, declared_output_paths, parse_condition};
use crate::json::canonical_text;
use crate::model::{
    Authored, Boundary, Composed, Include, Node, NodeContext, NodeKind, Pack, Runtime, TriggerRule,
    Workflow, string_enum_values,
};
use crate::read::input_env_key;

/// the original `INCLUDE_MAX_DEPTH`.
const INCLUDE_MAX_DEPTH: usize = 3;

/// A workflow after expansion.
#[derive(Clone)]
struct Expanded {
    nodes: Vec<Node>,
    returns: Option<String>,
    layers: Vec<Vec<String>>,
    sinks: Vec<String>,
}

type Memo = HashMap<String, Result<Expanded, String>>;

/// Expands every workflow of the pack in place. A workflow that cannot be expanded keeps an
/// empty DAG and says why in its `problems`.
pub(crate) fn expand_pack(pack: &mut Pack) {
    let mut memo = Memo::new();
    let names: Vec<String> = pack.workflows.iter().map(|w| w.qualified.clone()).collect();
    let mut results = Vec::new();
    for name in &names {
        results.push(expand_one(pack, name, &[], &mut memo));
    }
    let file_settings: Vec<String> = pack
        .settings
        .iter()
        .filter(|s| s.file)
        .map(|s| s.name.clone())
        .collect();
    for (workflow, result) in pack.workflows.iter_mut().zip(results) {
        match result {
            Ok(expanded) => {
                workflow.file_setting_reads = setting_reads(&expanded.nodes, &file_settings);
                if let Some(returns) = workflow.returns.as_mut() {
                    returns.node = expanded.returns.unwrap_or_default();
                }
                workflow.nodes = expanded.nodes;
                workflow.layers = expanded.layers;
                workflow.sinks = expanded.sinks;
            }
            Err(problem) => workflow.problems.push(problem),
        }
    }
}

fn expand_one(
    pack: &Pack,
    name: &str,
    stack: &[String],
    memo: &mut Memo,
) -> Result<Expanded, String> {
    let chain = || {
        stack
            .iter()
            .map(String::as_str)
            .chain([name])
            .collect::<Vec<_>>()
            .join(" -> ")
    };
    if stack.iter().any(|seen| seen == name) {
        return Err(format!("include cycle detected: {}", chain()));
    }
    if stack.len() > INCLUDE_MAX_DEPTH {
        return Err(format!(
            "include depth limit exceeded (max {INCLUDE_MAX_DEPTH} levels): {}",
            chain()
        ));
    }
    if let Some(cached) = memo.get(name) {
        return cached.clone();
    }
    let result = match pack.workflow(name) {
        Some(workflow) => expand_workflow(pack, workflow, stack, memo),
        None => Err(format!("include target '{name}' not found")),
    };
    memo.insert(name.to_string(), result.clone());
    result
}

/// What an include became: its nodes, and how the including workflow names its output.
struct Inlined {
    nodes: Vec<Node>,
    sinks: Vec<String>,
    primary_sink: String,
    forwarded: Vec<String>,
}

fn expand_workflow(
    pack: &Pack,
    workflow: &Workflow,
    stack: &[String],
    memo: &mut Memo,
) -> Result<Expanded, String> {
    let mut below = stack.to_vec();
    below.push(workflow.qualified.clone());
    let mut nodes: Vec<Node> = Vec::new();
    let mut includes: Vec<(String, Inlined)> = Vec::new();
    for authored in &workflow.authored {
        match authored {
            Authored::Node(node) => {
                let mut node = node.clone();
                // The workflow's model reaches every node of its own that names none
                // (`collapseWorkflowScope`); an include's nodes keep their block's.
                if node.model.is_none() {
                    node.model = workflow.model.clone();
                }
                if let NodeKind::ComposeFanOut {
                    include, each_as, ..
                } = &node.kind
                {
                    let child_name = include.clone();
                    let child = expand_one(pack, &child_name, &below, memo)
                        .map_err(|e| format!("Node '{}': {e}", node.id))?;
                    let mut with = node.with.clone();
                    with.insert(
                        each_as.clone().unwrap_or_else(|| "item".to_string()),
                        Value::Null,
                    );
                    let probe = Include {
                        id: node.id.clone(),
                        block: child_name.clone(),
                        depends_on: Vec::new(),
                        when: None,
                        trigger_rule: None,
                        with,
                    };
                    let inlined = inline(pack, &probe, &child_name, &child, node.id.clone())?;
                    for name in inlined.forwarded {
                        node.with
                            .insert(name.clone(), Value::String(format!("$INPUTS.{name}")));
                    }
                }
                nodes.push(node);
            }
            Authored::Include(include) => {
                let child = expand_one(pack, &include.block, &below, memo)
                    .map_err(|e| format!("Node '{}': {e}", include.id))?;
                let inlined = inline(
                    pack,
                    include,
                    &include.block,
                    &child,
                    boundary_id(&include.id),
                )?;
                nodes.extend(inlined.nodes.iter().cloned());
                includes.push((include.id.clone(), inlined));
            }
        }
    }

    // `bindIncludeRefs`: a dependency on an include is a dependency on its sinks, and a
    // reference to its output is a reference to the node it returns.
    let primary = |id: &str| -> String {
        includes
            .iter()
            .find(|(include, _)| include == id)
            .map_or_else(|| id.to_string(), |(_, i)| i.primary_sink.clone())
    };
    let sinks_of = |id: &str| -> Vec<String> {
        includes
            .iter()
            .find(|(include, _)| include == id)
            .map_or_else(|| vec![id.to_string()], |(_, i)| i.sinks.clone())
    };
    for node in &mut nodes {
        node.depends_on = node
            .depends_on
            .iter()
            .flat_map(|dep| sinks_of(dep))
            .collect();
        rename_node_refs(node, &primary, &sinks_of);
    }

    if let Some(problem) = structure_problem(&nodes) {
        return Err(problem);
    }
    let returns = workflow
        .returns
        .as_ref()
        .map(|returns| primary(&returns.node));
    if let Some(problem) = contract_problem(workflow, &nodes, returns.as_deref()) {
        return Err(problem);
    }
    // `withEngineResultSchemas`: the returns node is told how to write an ask.
    if let (Some(declared), Some(id)) = (&workflow.returns, &returns)
        && let (Some(field), Some(node)) =
            (&declared.asks, nodes.iter_mut().find(|node| &node.id == id))
        && let Some(schema) = node.output_format.as_mut()
    {
        add_asks_schema(schema, field, declared.options.as_deref());
    }
    let (layers, sinks) = plan(&nodes)
        .ok_or_else(|| "[GraphPlan] Cycle detected while planning workflow graph".to_string())?;
    Ok(Expanded {
        nodes,
        returns,
        layers,
        sinks,
    })
}

/// `boundaryIdComponent`: an include id as one component of a boundary id.
fn boundary_id(id: &str) -> String {
    let mut out = String::new();
    for byte in id.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

fn is_directive(value: &Value) -> bool {
    crate::expr::is_directive(value)
}

/// The bindings an agent or a script node reads: an included agent keeps the `with:` it had
/// as a command node of its block beside its other provenance.
fn bindings_mut(node: &mut Node) -> &mut Map<String, Value> {
    match (&node.kind, node.composed.as_mut()) {
        (NodeKind::Agent { .. }, Some(composed)) => &mut composed.bindings,
        _ => &mut node.with,
    }
}

fn bindings(node: &Node) -> &Map<String, Value> {
    match (&node.kind, node.composed.as_ref()) {
        (NodeKind::Agent { .. }, Some(composed)) => &composed.bindings,
        _ => &node.with,
    }
}

/// Renames node references in every place a node holds one (`rewriteNodeOutputRefs`).
fn rename_node_refs(
    node: &mut Node,
    rename: &dyn Fn(&str) -> String,
    dependency: &dyn Fn(&str) -> Vec<String>,
) {
    let code = |text: &str| rename_output_refs(text, rename);
    let values = |map: &mut Map<String, Value>| {
        for value in map.values_mut() {
            match value {
                Value::String(text) => *text = code(text),
                Value::Object(directive) => {
                    if let Some(Value::String(from)) = directive.get_mut("from") {
                        *from = code(from);
                    }
                }
                _ => {}
            }
        }
    };
    if let Some(when) = node.when.as_mut() {
        *when = rename_when_refs(when, rename);
    }
    if let Some(NodeContext::Resume(source)) = node.context.as_mut() {
        *source = rename(source);
    }
    if let Some(composed) = node.composed.as_mut() {
        for boundary in &mut composed.boundaries {
            boundary.depends_on = boundary
                .depends_on
                .iter()
                .flat_map(|dep| dependency(dep))
                .collect();
            if let Some(when) = boundary.when.as_mut() {
                *when = rename_when_refs(when, rename);
            }
        }
        values(&mut composed.inputs);
    }
    match &mut node.kind {
        NodeKind::Agent { prompt, .. } => *prompt = code(prompt),
        NodeKind::Exec { script, .. } => *script = code(script),
        NodeKind::ComposeFanOut { items, .. } => *items = code(items),
    }
    values(bindings_mut(node));
}

/// How `$INPUTS.<name>` is written into one kind of text at load.
enum Splice<'a> {
    /// The value's text; a directive cannot be written here.
    Refuse(&'a str),
    /// A shell body reads the value from its environment.
    Env,
    /// A prompt: a directive stays for run time and is noted in `read`.
    Prompt {
        shielded: &'a HashSet<String>,
        read: &'a mut Vec<String>,
    },
}

struct Macro<'a> {
    include: &'a Include,
    node_id: String,
    args: &'a Map<String, Value>,
    missing: &'a mut BTreeSet<String>,
}

impl Macro<'_> {
    fn splice(&mut self, text: &str, mut mode: Splice) -> Result<String, String> {
        let mut refused = None;
        let out = replace_input_refs(text, |name| {
            if let Splice::Prompt { shielded, .. } = &mode
                && shielded.contains(name)
            {
                return None;
            }
            let Some(value) = self.args.get(name) else {
                self.missing.insert(name.to_string());
                return None;
            };
            let directive = is_directive(value);
            match &mut mode {
                Splice::Env => Some(format!("\"${{{}}}\"", input_env_key(name))),
                Splice::Prompt { read, .. } if directive => {
                    read.push(name.to_string());
                    None
                }
                Splice::Refuse(place) if directive => {
                    refused.get_or_insert(format!(
                        "Node '{}': input '{name}' is a binding directive, which resolves at run time, but included node '{}' reads it in '{place}', which is substituted at load. Read it in a command or script node's 'with:', a bash or script node's {}, or an AI node's prompt.",
                        self.include.id,
                        self.node_id,
                        input_env_key(name)
                    ));
                    None
                }
                _ => Some(canonical_text(value)),
            }
        });
        refused.map_or(Ok(out), Err)
    }

    fn value(&mut self, value: &Value, place: &str) -> Result<Value, String> {
        let Value::String(text) = value else {
            return Ok(value.clone());
        };
        if let Some(name) = whole_inputs_ref(text) {
            return Ok(match self.args.get(name) {
                Some(passed) => passed.clone(),
                None => {
                    self.missing.insert(name.to_string());
                    value.clone()
                }
            });
        }
        self.splice(text, Splice::Refuse(place)).map(Value::String)
    }

    fn when(&mut self, when: &str) -> Result<String, String> {
        let expanded = self.splice(when, Splice::Refuse("when"))?;
        if expanded != when
            && parse_condition(when).is_some()
            && parse_condition(&expanded).is_none()
        {
            return Err(format!(
                "Node '{}': input substitution made included node '{}' field 'when' unparseable: \"{when}\" became \"{expanded}\". Put '$INPUTS.<name>' on the right-hand side of a comparison whose left-hand side is a node-output reference.",
                self.include.id, self.node_id
            ));
        }
        Ok(expanded)
    }

    /// Values of a map that holds whole values: a fan-out's `with:`, an inner include's inputs.
    fn values(
        &mut self,
        map: &mut Map<String, Value>,
        place: &str,
        binding: bool,
    ) -> Result<(), String> {
        for (name, slot) in map.iter_mut() {
            let here = format!("{place}.{name}");
            if is_directive(slot) {
                if let Some(default) = slot.get("if_skipped").cloned() {
                    let default = self.value(&default, &format!("{here}.if_skipped"))?;
                    if let Some(directive) = slot.as_object_mut() {
                        directive.insert("if_skipped".to_string(), default);
                    }
                }
                continue;
            }
            if binding && !slot.is_string() {
                continue;
            }
            let next = self.value(slot, &here)?;
            if binding && next.is_object() && !is_directive(&next) {
                return Err(format!(
                    "Node '{}': input substitution supplied an OBJECT to binding '{name}' of included node '{}' (value '{}'). Command/script binding values must be strings, numbers, booleans, null, arrays, or a binding directive '{{ from, if_skipped }}'.",
                    self.include.id,
                    self.node_id,
                    canonical_text(slot)
                ));
            }
            *slot = next;
        }
        Ok(())
    }

    /// `applyInputsMacro`: writes the include's inputs into one node of the block.
    fn apply(&mut self, node: &mut Node) -> Result<(), String> {
        if let Some(composed) = node.composed.as_mut() {
            for index in 0..composed.boundaries.len() {
                if let Some(when) = composed.boundaries[index].when.clone() {
                    composed.boundaries[index].when = Some(self.when(&when)?);
                }
            }
            let mut inputs = std::mem::take(&mut composed.inputs);
            self.values(&mut inputs, "composed.inputs", false)?;
            if let Some(composed) = node.composed.as_mut() {
                composed.inputs = inputs;
            }
        }
        let fan_out = matches!(node.kind, NodeKind::ComposeFanOut { .. });
        let mut own = std::mem::take(bindings_mut(node));
        self.values(&mut own, "with", !fan_out)?;
        if let Some(when) = node.when.clone() {
            node.when = Some(self.when(&when)?);
        }
        let mut read = Vec::new();
        match &mut node.kind {
            NodeKind::Agent { prompt, .. } => {
                let shielded: HashSet<String> = own.keys().cloned().collect();
                *prompt = self.splice(
                    prompt,
                    Splice::Prompt {
                        shielded: &shielded,
                        read: &mut read,
                    },
                )?;
            }
            NodeKind::Exec {
                runtime: Runtime::Sh,
                script,
                ..
            } => *script = self.splice(script, Splice::Env)?,
            NodeKind::Exec { script, .. } => {
                if let Some(name) = input_refs(script).first() {
                    return Err(format!(
                        "Node '{}': included node '{}' script uses '$INPUTS.{name}', which would splice the input value into script source. Read it from the environment as {} instead.",
                        self.include.id,
                        self.node_id,
                        input_env_key(name)
                    ));
                }
            }
            NodeKind::ComposeFanOut { items, .. } => {
                *items = self.splice(items, Splice::Refuse("fan_out.items"))?
            }
        }
        // A directive a prompt reads becomes a binding of the node, resolved when it runs.
        for name in read {
            if let Some(value) = self.args.get(&name) {
                own.insert(name, value.clone());
            }
        }
        *bindings_mut(node) = own;
        Ok(())
    }
}

/// `resolveDeclaredInputs` for an include, with the pass-through of undeclared pack settings
/// that `includeInputs` gives a block of the same pack.
fn include_inputs(
    pack: &Pack,
    include: &Include,
    child: &Workflow,
) -> Result<Map<String, Value>, String> {
    let Some(declared) = &child.inputs else {
        return Ok(include.with.clone());
    };
    let is_declared = |name: &str| declared.iter().any(|input| input.name == name);
    let passes_setting = |name: &str| pack.setting(name).is_some() && !is_declared(name);
    let undeclared: Vec<&String> = include
        .with
        .keys()
        .filter(|name| !is_declared(name) && !passes_setting(name))
        .collect();
    let plural = |count: usize| if count == 1 { "" } else { "s" };
    let quoted = |names: &[&String]| {
        names
            .iter()
            .map(|name| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let callee = format!("included block '{}'", child.qualified);
    if !undeclared.is_empty() {
        let mut names: Vec<&str> = declared.iter().map(|input| input.name.as_str()).collect();
        names.sort_unstable();
        let listed = if names.is_empty() {
            "(none)".to_string()
        } else {
            names.join(", ")
        };
        return Err(format!(
            "Node '{}': {callee} does not declare input{} {}. Declared inputs: {listed}.",
            include.id,
            plural(undeclared.len()),
            quoted(&undeclared)
        ));
    }
    let mut resolved = Map::new();
    let mut missing = Vec::new();
    for input in declared {
        match include.with.get(&input.name).or(input.default.as_ref()) {
            Some(value) => {
                resolved.insert(input.name.clone(), value.clone());
            }
            None if input.required => missing.push(&input.name),
            None => {}
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "Node '{}': {callee} requires input{} {}. Pass {} through 'with:'.",
            include.id,
            plural(missing.len()),
            quoted(&missing),
            if missing.len() == 1 { "it" } else { "them" }
        ));
    }
    for (name, value) in include.with.iter().filter(|(name, _)| passes_setting(name)) {
        resolved.insert(name.clone(), value.clone());
    }
    Ok(resolved)
}

/// The `INPUTS_*` variables a script body reads, as the original `scanEnvironmentReads` finds them.
fn environment_reads(source: &str, runtime: Runtime) -> Vec<String> {
    let is_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut reads = Vec::new();
    let mut after = |marker: &str, quoted: bool, key: &dyn Fn(&str) -> String| {
        for (at, _) in source.match_indices(marker) {
            let mut rest = &source[at + marker.len()..];
            if quoted {
                rest = rest.trim_start();
                let Some(quote) = rest.chars().next().filter(|c| *c == '"' || *c == '\'') else {
                    continue;
                };
                rest = &rest[quote.len_utf8()..];
            }
            let end = rest
                .find(|c: char| !(is_name(c) || (quoted && c == '-')))
                .unwrap_or(rest.len());
            if end > 0 {
                reads.push(key(&rest[..end]));
            }
        }
    };
    let same = |name: &str| name.to_string();
    match runtime {
        Runtime::Sh => {
            after("${", false, &same);
            after("$", false, &same);
        }
        Runtime::Bun => {
            after("process.env.", false, &same);
            after("process.env[", true, &same);
            if source.contains("\"foundry:script\"") || source.contains("'foundry:script'") {
                after("input(", true, &|name| input_env_key(name));
            }
        }
        Runtime::Uv => {
            after("os.environ[", true, &same);
            after("os.environ.get(", true, &same);
        }
    }
    reads.retain(|name| name.starts_with("INPUTS_"));
    reads
}

/// The source a script node runs, when it can be read: its body, or its named file.
fn script_source(pack: &Pack, node: &Node) -> Option<(String, Runtime)> {
    match &node.kind {
        NodeKind::Exec {
            runtime,
            script,
            named: None,
        } => Some((script.clone(), *runtime)),
        NodeKind::Exec {
            runtime,
            named: Some(named),
            ..
        } => std::fs::read_to_string(pack.dir.join(&named.path))
            .ok()
            .map(|text| (text, *runtime)),
        _ => None,
    }
}

/// Splices a block into the workflow that includes it (`inlineInclude`).
fn inline(
    pack: &Pack,
    include: &Include,
    child_name: &str,
    child: &Expanded,
    include_id: String,
) -> Result<Inlined, String> {
    let workflow = pack
        .workflow(child_name)
        .ok_or_else(|| format!("include target '{child_name}' not found"))?;
    let passed = include_inputs(pack, include, workflow)?;
    let prefix = format!("{}__", include.id);
    let top: HashSet<&str> = child.nodes.iter().map(|node| node.id.as_str()).collect();
    let entry_rules: Vec<TriggerRule> = child
        .nodes
        .iter()
        .filter(|node| node.depends_on.is_empty())
        .map(|node| {
            node.trigger_rule
                .or(include.trigger_rule)
                .unwrap_or(TriggerRule::AllSuccess)
        })
        .collect();
    if entry_rules.is_empty() {
        return Err(format!(
            "Node '{}': included workflow '{child_name}' has no entry node",
            include.id
        ));
    }
    // `sessionColdIds`: the nodes no agent of the block runs before.
    let mut warm: HashMap<&str, bool> = HashMap::new();
    for layer in &child.layers {
        for id in layer {
            if let Some(node) = child.nodes.iter().find(|node| &node.id == id) {
                let follows = node
                    .depends_on
                    .iter()
                    .any(|dep| warm.get(dep.as_str()).copied().unwrap_or(false));
                warm.insert(
                    &node.id,
                    follows || matches!(node.kind, NodeKind::Agent { .. }),
                );
            }
        }
    }
    let cold = |node: &Node| {
        !node
            .depends_on
            .iter()
            .any(|dep| warm.get(dep.as_str()).copied().unwrap_or(false))
    };
    let rename = |id: &str| {
        if top.contains(id) {
            format!("{prefix}{id}")
        } else {
            id.to_string()
        }
    };
    let gated = !include.depends_on.is_empty() || include.when.is_some();

    let pass = |inputs: &Map<String, Value>,
                forwarded: &[String]|
     -> Result<(Vec<Node>, BTreeSet<String>), String> {
        let mut missing = BTreeSet::new();
        let mut nodes = Vec::new();
        for original in &child.nodes {
            let mut node = original.clone();
            let entry = original.depends_on.is_empty();
            let fresh = node.composed.is_none();
            if fresh {
                // `materializeBlockCommandPrompts`: a command node of the block becomes an
                // inline prompt, and may read only the block's own nodes.
                let mut own = Map::new();
                if let NodeKind::Agent { prompt, command } = &mut node.kind {
                    if let Some(name) = command.take()
                        && let Some((at, found)) = output_refs(prompt)
                            .into_iter()
                            .find(|(_, r)| r.id != "INPUTS" && !top.contains(r.id))
                    {
                        return Err(format!(
                            "Node '{}': included workflow '{child_name}' node '{}' command '{name}' references '{}' outside its workflow namespace. Declare it under '{child_name}' inputs:, pass the caller value through '{}' with:, and read it as '$INPUTS.<name>' instead.",
                            include.id,
                            original.id,
                            &prompt[at..at + found.len],
                            include.id
                        ));
                    }
                    own = std::mem::take(&mut node.with);
                }
                node.composed = Some(Composed {
                    origin: child_name.to_string(),
                    node_id: original.id.clone(),
                    includes: Vec::new(),
                    inputs: Map::new(),
                    forwarded: Vec::new(),
                    bindings: own,
                    boundaries: Vec::new(),
                    block_session_start: false,
                });
            } else if let Some(composed) = node.composed.as_mut() {
                for boundary in &mut composed.boundaries {
                    boundary.include_id = format!("{include_id}__{}", boundary.include_id);
                }
            }
            rename_node_refs(&mut node, &rename, &|id| vec![rename(id)]);
            Macro {
                include,
                node_id: original.id.clone(),
                args: inputs,
                missing: &mut missing,
            }
            .apply(&mut node)?;
            // `markComposedNode`: the node remembers which include brought it in.
            if let Some(composed) = node.composed.as_mut() {
                composed.includes.insert(0, include.id.clone());
                composed.block_session_start |= cold(original);
                if fresh {
                    composed.inputs = inputs.clone();
                    composed.forwarded = forwarded.to_vec();
                } else {
                    composed.forwarded.retain(|name| forwarded.contains(name));
                }
                if gated {
                    composed.boundaries.insert(
                        0,
                        Boundary {
                            include_id: include_id.clone(),
                            workflow: child_name.to_string(),
                            depends_on: include.depends_on.clone(),
                            entry_trigger_rules: entry_rules.clone(),
                            when: include.when.clone(),
                            is_entry: entry,
                            entry_trigger_rule: entry.then(|| {
                                original
                                    .trigger_rule
                                    .or(include.trigger_rule)
                                    .unwrap_or(TriggerRule::AllSuccess)
                            }),
                        },
                    );
                }
            }
            node.id = format!("{prefix}{}", original.id);
            if entry {
                // `attachIncludeGate`: the block's entry nodes wait for what the include waits for.
                if !include.depends_on.is_empty() {
                    node.depends_on = include.depends_on.clone();
                }
                if let Some(gate) = &include.when {
                    node.when = Some(match node.when.take() {
                        None => gate.clone(),
                        Some(own) if gate.contains("||") || own.contains("||") => {
                            return Err(format!(
                                "Node '{}': cannot combine the include's when ('{gate}') with entry node '{}' own when ('{own}') because one side uses '||'. The when: grammar has no parentheses and '&&' binds tighter than '||', so combining would change precedence — put the gate only on the include node, or gate inside the block.",
                                include.id, original.id
                            ));
                        }
                        Some(own) => format!("{gate} && {own}"),
                    });
                }
                if node.trigger_rule.is_none() {
                    node.trigger_rule = include.trigger_rule;
                }
            } else {
                node.depends_on = original.depends_on.iter().map(|dep| rename(dep)).collect();
            }
            nodes.push(node);
        }
        Ok((nodes, missing))
    };

    let (mut nodes, mut missing) = pass(&passed, &[])?;
    // A block of the same pack reads the pack's settings without its includer writing them:
    // each one it reads and was not passed is forwarded as `$INPUTS.<name>`.
    let mut env_reads: HashSet<String> = HashSet::new();
    for node in child.nodes.iter().filter(|node| node.composed.is_none()) {
        if let Some((source, runtime)) = script_source(pack, node) {
            let bound: HashSet<String> = match &node.kind {
                NodeKind::Exec {
                    runtime: Runtime::Sh,
                    ..
                } => HashSet::new(),
                _ => node.with.keys().map(|name| input_env_key(name)).collect(),
            };
            env_reads.extend(
                environment_reads(&source, runtime)
                    .into_iter()
                    .filter(|name| !bound.contains(name)),
            );
        }
    }
    let forwarded: Vec<String> = pack
        .settings
        .iter()
        .map(|setting| setting.name.clone())
        .filter(|name| {
            !passed.contains_key(name)
                && (missing.contains(name) || env_reads.contains(&input_env_key(name)))
        })
        .collect();
    if !forwarded.is_empty() {
        let mut inputs = passed.clone();
        for name in &forwarded {
            inputs.insert(name.clone(), Value::String(format!("$INPUTS.{name}")));
        }
        (nodes, missing) = pass(&inputs, &forwarded)?;
    }
    if !missing.is_empty() {
        let names: Vec<String> = missing
            .iter()
            .map(|name| format!("$INPUTS.{name}"))
            .collect();
        return Err(format!(
            "Node '{}': included block '{}' references missing input{} {}. Pass {} through 'with:'.",
            include.id,
            include.block,
            if names.len() == 1 { "" } else { "s" },
            names.join(", "),
            if names.len() == 1 { "it" } else { "them" }
        ));
    }
    let returns = child
        .returns
        .clone()
        .or_else(|| child.sinks.first().cloned())
        .unwrap_or_default();
    Ok(Inlined {
        nodes,
        sinks: child
            .sinks
            .iter()
            .map(|id| format!("{prefix}{id}"))
            .collect(),
        primary_sink: format!("{prefix}{returns}"),
        forwarded,
    })
}

/// the original plan (`planResolvedNodes`): the layers nodes run in and the nodes nothing waits for.
fn plan(nodes: &[Node]) -> Option<(Vec<Vec<String>>, Vec<String>)> {
    let mut degree: HashMap<&str, usize> = nodes
        .iter()
        .map(|node| (node.id.as_str(), node.depends_on.len()))
        .collect();
    let mut dependents: HashMap<&str, Vec<&str>> = HashMap::new();
    for node in nodes {
        for dep in &node.depends_on {
            dependents.entry(dep.as_str()).or_default().push(&node.id);
        }
    }
    let mut layers: Vec<Vec<String>> = Vec::new();
    let mut ready: Vec<&str> = nodes
        .iter()
        .filter(|node| node.depends_on.is_empty())
        .map(|node| node.id.as_str())
        .collect();
    let mut placed = 0;
    while !ready.is_empty() {
        placed += ready.len();
        let mut next = Vec::new();
        for id in &ready {
            for dependent in dependents.get(id).into_iter().flatten() {
                if let Some(left) = degree.get_mut(dependent) {
                    *left = left.saturating_sub(1);
                    if *left == 0 {
                        next.push(*dependent);
                    }
                }
            }
        }
        layers.push(ready.iter().map(|id| id.to_string()).collect());
        ready = next;
    }
    if placed < nodes.len() {
        return None;
    }
    let depended: HashSet<&str> = nodes
        .iter()
        .flat_map(|node| node.depends_on.iter().map(String::as_str))
        .collect();
    let sinks = nodes
        .iter()
        .filter(|node| !depended.contains(node.id.as_str()))
        .map(|node| node.id.clone())
        .collect();
    Some((layers, sinks))
}

/// Every node `id` waits for, directly or not (`transitiveDepsLookup`).
fn upstream<'a>(nodes: &'a [Node], id: &str) -> HashSet<&'a str> {
    let mut seen = HashSet::new();
    let mut stack: Vec<&str> = nodes
        .iter()
        .filter(|node| node.id == id)
        .flat_map(|node| node.depends_on.iter().map(String::as_str))
        .collect();
    while let Some(dep) = stack.pop() {
        if seen.insert(dep) {
            stack.extend(
                nodes
                    .iter()
                    .filter(|node| node.id == dep)
                    .flat_map(|node| node.depends_on.iter().map(String::as_str)),
            );
        }
    }
    seen
}

/// The texts of a node that may hold a reference, with the field name Legacy reports.
fn reference_sources(node: &Node) -> Vec<(String, &str)> {
    let mut sources = Vec::new();
    match &node.kind {
        NodeKind::Agent { prompt, command } => sources.push((
            command
                .as_ref()
                .map_or_else(|| "prompt".to_string(), |name| format!("command {name}.md")),
            prompt.as_str(),
        )),
        NodeKind::Exec {
            runtime: Runtime::Sh,
            script,
            ..
        } => sources.push(("bash".to_string(), script.as_str())),
        NodeKind::Exec { script, .. } => sources.push(("script".to_string(), script.as_str())),
        NodeKind::ComposeFanOut { items, .. } => {
            sources.push(("fan_out.items".to_string(), items.as_str()))
        }
    }
    let inputs = node
        .composed
        .as_ref()
        .map(|composed| ("composed.inputs", &composed.inputs));
    for (place, map) in [Some(("with", bindings(node))), inputs]
        .into_iter()
        .flatten()
    {
        for (name, value) in map {
            match value {
                Value::String(text) => sources.push((format!("{place}.{name}"), text.as_str())),
                Value::Object(directive) => {
                    if let Some(Value::String(from)) = directive.get("from") {
                        sources.push((format!("{place}.{name}.from"), from.as_str()));
                    }
                }
                _ => {}
            }
        }
    }
    sources
}

/// The first structural fault of an expanded DAG, in the order Legacy looks for them
/// (`validateDagStructure`).
fn structure_problem(nodes: &[Node]) -> Option<String> {
    let mut ids = HashSet::new();
    for node in nodes {
        if !ids.insert(node.id.as_str()) {
            return Some(format!("Duplicate node id: '{}'", node.id));
        }
    }
    for node in nodes {
        if let Some(dep) = node
            .depends_on
            .iter()
            .find(|dep| !ids.contains(dep.as_str()))
        {
            return Some(format!(
                "Node '{}' depends_on unknown node '{dep}'",
                node.id
            ));
        }
    }
    if plan(nodes).is_none() {
        // Kahn's algorithm leaves exactly the nodes on or behind a cycle unplaced.
        let mut degree: HashMap<&str, usize> = nodes
            .iter()
            .map(|node| (node.id.as_str(), node.depends_on.len()))
            .collect();
        let mut ready: Vec<&str> = nodes
            .iter()
            .filter(|node| node.depends_on.is_empty())
            .map(|node| node.id.as_str())
            .collect();
        while let Some(id) = ready.pop() {
            for node in nodes
                .iter()
                .filter(|node| node.depends_on.iter().any(|dep| dep == id))
            {
                if let Some(left) = degree.get_mut(node.id.as_str()) {
                    *left -= node
                        .depends_on
                        .iter()
                        .filter(|dep| *dep == id)
                        .count()
                        .min(*left);
                    if *left == 0 {
                        ready.push(&node.id);
                    }
                }
            }
        }
        let stuck: Vec<&str> = nodes
            .iter()
            .map(|node| node.id.as_str())
            .filter(|id| degree.get(id).copied().unwrap_or(0) > 0)
            .collect();
        return Some(format!("Cycle detected among nodes: {}", stuck.join(", ")));
    }
    let schema_paths = |id: &str| {
        nodes
            .iter()
            .find(|node| node.id == id)
            .and_then(|node| declared_output_paths(node.output_format.as_ref()))
    };
    let unknown = "In a composed workflow, pass caller data through declared 'inputs:' and caller 'with:' instead of referencing a caller node directly";
    for node in nodes {
        for (field, text) in reference_sources(node) {
            if let Err(error) = assert_supported_output_refs(text) {
                return Some(format!(
                    "Node '{}' field '{field}': {}",
                    node.id, error.message
                ));
            }
            for (at, found) in output_refs(text) {
                if found.id == "INPUTS" {
                    continue;
                }
                if !ids.contains(found.id) {
                    return Some(format!(
                        "Node '{}' field '{field}' references unknown node '${}.output'. {unknown}",
                        node.id, found.id
                    ));
                }
                if let (Some(path), Some(paths)) = (found.field, schema_paths(found.id))
                    && let Err(error) = crate::expr::assert_declared_path(
                        &paths,
                        found.id,
                        path,
                        &text[at..at + found.len],
                    )
                {
                    return Some(format!(
                        "Node '{}' field '{field}': {}",
                        node.id, error.message
                    ));
                }
            }
        }
        if let Some(when) = &node.when {
            if let Err(error) = crate::expr::assert_supported_condition(when) {
                return Some(format!(
                    "Node '{}' field 'when': {}",
                    node.id, error.message
                ));
            }
            let Some(expression) = parse_condition(when) else {
                let grouped = when.contains('(') || when.contains(')');
                let hint = if grouped {
                    "Grouping parentheses are not supported; use"
                } else {
                    "Use"
                };
                return Some(format!(
                    "Node '{}' field 'when' has unsupported condition syntax: \"{when}\". {hint} comparisons joined by '&&'/'||' (AND binds tighter), or compute a decision in a script node",
                    node.id
                ));
            };
            for atom in expression.iter().flatten() {
                let AtomRef::Node { id, field } = &atom.reference else {
                    continue;
                };
                if !ids.contains(id.as_str()) {
                    let shown = field
                        .as_deref()
                        .map_or_else(|| "output".to_string(), |field| format!("output.{field}"));
                    return Some(format!(
                        "Node '{}' field 'when' references unknown node '${id}.{shown}'. {unknown}",
                        node.id
                    ));
                }
                if let (Some(path), Some(paths)) = (field, schema_paths(id)) {
                    let reference = format!("${id}.output.{path}");
                    if let Err(error) =
                        crate::expr::assert_declared_path(&paths, id, path, &reference)
                    {
                        return Some(format!(
                            "Node '{}' field 'when': {}",
                            node.id, error.message
                        ));
                    }
                }
            }
        }
    }
    for node in nodes {
        let before = upstream(nodes, &node.id);
        if let NodeKind::ComposeFanOut { items, .. } = &node.kind
            && let Some((_, found)) = output_refs(items).first()
            && !before.contains(found.id)
        {
            return Some(format!(
                "Node '{}' fan_out.items references '${}.output', which is not an upstream dependency — add '{}' to '{}'.depends_on so its item array is produced first",
                node.id, found.id, found.id, node.id
            ));
        }
        for (name, value) in bindings(node) {
            let producers: Vec<&str> = match value {
                Value::String(text) => output_refs(text)
                    .into_iter()
                    .map(|(_, found)| found.id)
                    .filter(|id| *id != "INPUTS")
                    .collect(),
                Value::Object(directive) => directive
                    .get("from")
                    .and_then(Value::as_str)
                    .and_then(whole_output_ref)
                    .map(|(id, _)| id)
                    .into_iter()
                    .collect(),
                _ => Vec::new(),
            };
            if let Some(producer) = producers
                .into_iter()
                .find(|id| ids.contains(id) && !before.contains(id))
            {
                return Some(format!(
                    "Node '{}' binding 'with.{name}' references '${producer}.output', which is not an upstream dependency — add '{producer}' to '{}'.depends_on so its value is produced first",
                    node.id, node.id
                ));
            }
        }
    }
    None
}

/// The first fault of a workflow's `returns:` against its returns node
/// (`validateWorkflowResultContract`).
fn contract_problem(workflow: &Workflow, nodes: &[Node], returns: Option<&str>) -> Option<String> {
    let declared = workflow.returns.as_ref()?;
    if declared.options.is_some() && declared.asks.is_none() {
        return Some(
            "Workflow returns.options declares the options of asks; declare returns.asks too"
                .to_string(),
        );
    }
    if !declared.ends.is_empty() && declared.outcome.is_none() {
        return Some("Workflow declares returns.ends but no returns.outcome; returns.ends names outcomes, so it needs returns.outcome".to_string());
    }
    if !declared.ends.is_empty() && workflow.observes {
        return Some("Workflow declares both observes: true and returns.ends; a run that observes an item is not one of its steps, so it never ends the item".to_string());
    }
    let fields: Vec<(&str, &String)> = [
        ("outcome", &declared.outcome),
        ("asks", &declared.asks),
        ("summary", &declared.summary),
    ]
    .into_iter()
    .filter_map(|(key, field)| field.as_ref().map(|field| (key, field)))
    .collect();
    for (index, (key, field)) in fields.iter().enumerate() {
        if let Some((other, _)) = fields[..index].iter().find(|(_, earlier)| earlier == field) {
            return Some(format!(
                "Workflow returns.{key}: '{field}' names the same property as returns.{other}; each names a different value"
            ));
        }
    }
    let id = returns.unwrap_or_default();
    let Some(node) = nodes.iter().find(|node| node.id == id) else {
        return Some(format!(
            "Workflow declares returns: '{id}' but no top-level node has that id"
        ));
    };
    for (key, field) in fields {
        let subject = format!("Workflow returns.{key}: '{field}'");
        if matches!(node.kind, NodeKind::ComposeFanOut { .. }) {
            return Some(format!(
                "{subject} cannot select composed fan-out node '{id}' because its runtime output is an aggregate array; select a collector node instead"
            ));
        }
        let Some(schema) = node.output_format.as_ref() else {
            return Some(format!(
                "{subject} selects node '{id}', but that node declares no output_format"
            ));
        };
        if schema.get("type").and_then(Value::as_str) != Some("object") {
            return Some(format!(
                "{subject} requires node '{id}' output_format to declare type: object"
            ));
        }
        let property = schema
            .get("properties")
            .and_then(|properties| properties.get(field));
        let required = schema
            .get("required")
            .and_then(Value::as_array)
            .is_some_and(|list| list.iter().any(|name| name.as_str() == Some(field)));
        match key {
            "asks" => {
                if property.is_some_and(|property| {
                    *property != crate::asks::asks_schema(declared.options.as_deref())
                }) {
                    return Some(format!(
                        "{subject} on node '{id}': the engine defines this property; remove it from output_format"
                    ));
                }
            }
            "summary" => {
                if property
                    .and_then(|property| property.get("type"))
                    .and_then(Value::as_str)
                    != Some("string")
                {
                    return Some(format!(
                        "{subject} must be declared in node '{id}' output_format properties with type: string"
                    ));
                }
            }
            _ => {
                let Some(property) = property else {
                    let names: Vec<&str> = schema
                        .get("properties")
                        .and_then(Value::as_object)
                        .map(|p| p.keys().map(String::as_str).collect())
                        .unwrap_or_default();
                    let listed = if names.is_empty() {
                        String::new()
                    } else {
                        format!(" (declared: {})", names.join(", "))
                    };
                    return Some(format!(
                        "{subject} is not declared in node '{id}' output_format properties{listed}"
                    ));
                };
                if !required {
                    return Some(format!(
                        "{subject} must be listed in node '{id}' output_format.required"
                    ));
                }
                if property.get("type").and_then(Value::as_str) != Some("boolean") {
                    let Some(values) = string_enum_values(schema, field) else {
                        return Some(format!(
                            "{subject} on node '{id}' must declare type: boolean, or type: string with a non-empty enum of strings"
                        ));
                    };
                    if values.iter().any(String::is_empty) {
                        return Some(format!(
                            "Workflow '{}' returns.outcome: '{field}' on node '{id}' declares an empty string in its enum; an outcome must be a name, so give it one",
                            workflow.qualified
                        ));
                    }
                }
            }
        }
    }
    if let Some(field) = &declared.outcome {
        let values = node
            .output_format
            .as_ref()
            .and_then(|schema| string_enum_values(schema, field))
            .unwrap_or_else(|| vec!["succeeded".to_string(), "failed".to_string()]);
        for (index, value) in declared.ends.iter().enumerate() {
            if !values.contains(value) {
                return Some(format!(
                    "Workflow returns.ends names '{value}', which returns.outcome: '{field}' cannot take (it takes: {})",
                    values.join(", ")
                ));
            }
            if declared.ends[..index].contains(value) {
                return Some(format!(
                    "Workflow returns.ends names '{value}' twice; name each outcome once"
                ));
            }
        }
    }
    None
}

/// The `file: true` settings a workflow's nodes read, sorted (`packSettingReads`): a path the
/// engine must find on disk before it starts a run of the workflow.
fn setting_reads(nodes: &[Node], file_settings: &[String]) -> Vec<String> {
    let mut reads: BTreeSet<String> = BTreeSet::new();
    let scan = |text: &str, reads: &mut BTreeSet<String>| {
        for name in input_refs(text) {
            if file_settings.iter().any(|setting| setting == name) {
                reads.insert(name.to_string());
            }
        }
    };
    for node in nodes {
        if let Some(when) = &node.when {
            scan(when, &mut reads);
        }
        for (_, text) in reference_sources(node) {
            scan(text, &mut reads);
        }
        for value in bindings(node).values() {
            if let Some(Value::String(default)) = value.get("if_skipped") {
                scan(default, &mut reads);
            }
        }
        if let NodeKind::Exec {
            runtime,
            script,
            named,
        } = &node.kind
            && ((named.is_none() && crate::load::is_inline_script(script))
                || *runtime == Runtime::Sh)
        {
            let bound: HashSet<String> = if *runtime == Runtime::Sh {
                HashSet::new()
            } else {
                node.with.keys().map(|name| input_env_key(name)).collect()
            };
            for env in environment_reads(script, *runtime) {
                if let Some(setting) = file_settings
                    .iter()
                    .find(|setting| input_env_key(setting) == env && !bound.contains(&env))
                {
                    reads.insert(setting.clone());
                }
            }
        }
    }
    reads.into_iter().collect()
}
