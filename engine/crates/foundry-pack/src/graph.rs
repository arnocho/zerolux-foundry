use serde_json::{Map, Value, json};

use crate::document::{check_groups, ungrouped};
use crate::model::{
    Binding, InputSource, Linked, ModelRef, Node, NodeKind, Pack, Trigger, Workflow,
};
use crate::wiring::{Start, StartTrigger, Wiring};

/// What the engine knows at run time about one slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    /// The slot's full resource name.
    pub resource: String,
    /// The capacity recorded for the slot, when a start has used it.
    pub limit: Option<u32>,
    /// How many runs hold it now.
    pub held: u32,
}

/// What the graph shows that the pack and the wiring do not hold: where things are installed
/// and how busy the slots are.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GraphContext {
    /// The folder a start's file is shown under (`<dir>/<start name>.json`).
    pub starts_dir: String,
    /// How the pack was loaded (`installed`).
    pub source: String,
    /// The folder the pack was loaded from, as shown to the operator.
    pub dir: String,
    /// The file that holds the project's pack settings, as shown to the operator.
    pub settings_file: String,
    /// What is wrong with that file.
    pub settings_problems: Vec<String>,
    /// The slots the engine has a record for.
    pub slots: Vec<Slot>,
}

fn link_json(linked: Option<&Linked>, inputs: &[(String, InputSource)]) -> Value {
    let Some(linked) = linked else {
        return Value::Null;
    };
    let mut out = Map::new();
    out.insert("kind".into(), json!(linked.kind));
    out.insert("holder".into(), json!(linked.holder));
    if let Some(items) = &linked.items {
        out.insert("items".into(), json!(items));
    }
    let entries: Map<String, Value> = inputs
        .iter()
        .filter_map(|(name, source)| match source {
            InputSource::Entry(pointer) => Some((name.clone(), json!(pointer))),
            _ => None,
        })
        .collect();
    out.insert("entries".into(), Value::Object(entries));
    Value::Object(out)
}

/// One end of an arrow: the stage, and the outcome or the settled asks that leave it.
#[derive(Clone, PartialEq)]
enum From {
    Outcome {
        stage: String,
        outcome: String,
    },
    Settled {
        stage: String,
        settled: &'static str,
        option: Option<String>,
    },
}

impl From {
    fn stage(&self) -> &str {
        match self {
            Self::Outcome { stage, .. } | Self::Settled { stage, .. } => stage,
        }
    }

    fn json(&self) -> Value {
        match self {
            Self::Outcome { stage, outcome } => json!({ "stage": stage, "outcome": outcome }),
            Self::Settled {
                stage,
                settled,
                option: Some(option),
            } => json!({ "stage": stage, "settled": settled, "option": option }),
            Self::Settled {
                stage,
                settled,
                option: None,
            } => json!({ "stage": stage, "settled": settled }),
        }
    }
}

struct Declared {
    from: From,
    to: String,
    linked: Value,
    binding: String,
    problems: Vec<String>,
}

struct Installed {
    from: From,
    to: String,
    linked: Value,
    name: String,
    resource: String,
    capacity: u32,
    starts_step: bool,
}

struct Arrow {
    from: From,
    to: String,
    linked: Value,
    declared: Option<(String, Vec<String>)>,
    installed: Option<usize>,
}

fn declared_arrows(pack: &Pack, bindings: &[Binding]) -> Vec<Declared> {
    let mut arrows = Vec::new();
    for binding in bindings {
        let mut problems = Vec::new();
        let mut stage = |name: &str| {
            if pack.workflow(name).is_none() {
                problems.push(format!("names workflow '{name}', which is not a stage of pack '{}' as it loaded; see discoveryErrors", pack.key));
            }
            pack.qualify(name)
        };
        match &binding.trigger {
            Trigger::RunEnded {
                workflow,
                outcomes,
                linked,
                ..
            } => {
                let (to, source) = (stage(&binding.workflow), stage(workflow));
                for outcome in outcomes {
                    arrows.push(Declared {
                        from: From::Outcome {
                            stage: source.clone(),
                            outcome: outcome.clone(),
                        },
                        to: to.clone(),
                        linked: link_json(linked.as_ref(), &binding.inputs),
                        binding: binding.id.clone(),
                        problems: problems.clone(),
                    });
                }
            }
            Trigger::AsksSettled {
                workflow,
                settled,
                options,
                ..
            } => {
                let (to, source) = (stage(&binding.workflow), stage(workflow));
                let each: Vec<Option<String>> = if options.is_empty() {
                    vec![None]
                } else {
                    options.iter().cloned().map(Some).collect()
                };
                for option in each {
                    arrows.push(Declared {
                        from: From::Settled {
                            stage: source.clone(),
                            settled: settled.as_str(),
                            option,
                        },
                        to: to.clone(),
                        linked: Value::Null,
                        binding: binding.id.clone(),
                        problems: problems.clone(),
                    });
                }
            }
            Trigger::Fire | Trigger::Event(_) => {}
        }
    }
    arrows
}

fn installed_arrows(pack: &Pack, starts: &[Start]) -> Vec<Installed> {
    starts
        .iter()
        .filter_map(|start| {
            let (from, linked, starts_step) = match &start.trigger {
                StartTrigger::RunEnded {
                    workflow,
                    outcome,
                    linked,
                    ..
                } => (
                    From::Outcome {
                        stage: workflow.clone(),
                        outcome: outcome.clone(),
                    },
                    link_json(linked.as_ref(), &start.inputs),
                    // A run that only observes its item is not a step of it.
                    pack.workflow(&start.workflow)
                        .is_some_and(|workflow| !workflow.observes),
                ),
                StartTrigger::AsksSettled {
                    workflow,
                    settled,
                    option,
                    ..
                } => (
                    From::Settled {
                        stage: workflow.clone(),
                        settled: settled.as_str(),
                        option: option.clone(),
                    },
                    Value::Null,
                    true,
                ),
                StartTrigger::Fire | StartTrigger::Event(_) => return None,
            };
            Some(Installed {
                from,
                to: start.workflow.clone(),
                linked,
                name: start.name.clone(),
                resource: start.resource.clone(),
                capacity: start.capacity,
                starts_step,
            })
        })
        .collect()
}

fn roles(workflow: &Workflow) -> Value {
    let mut seen: Vec<(String, String)> = Vec::new();
    for node in &workflow.nodes {
        if let Some(model @ ModelRef::Preference(_)) = &node.model {
            for role in model.roles() {
                let pair = (role.clone(), model.fallback().to_string());
                if !seen.contains(&pair) {
                    seen.push(pair);
                }
            }
        }
    }
    seen.into_iter()
        .map(|(role, fallback)| json!({ "role": role, "fallback": fallback }))
        .collect()
}

fn nodes_json(nodes: &[Node]) -> Value {
    nodes
        .iter()
        .map(|node| {
            let blocks: Vec<Value> = node
                .composed
                .iter()
                .flat_map(|composed| &composed.boundaries)
                .map(|boundary| json!({ "include": boundary.include_id, "workflow": boundary.workflow }))
                .collect();
            let mut out = Map::new();
            out.insert("id".into(), json!(node.id));
            out.insert("kind".into(), json!(node.kind_name()));
            out.insert("dependsOn".into(), json!(node.depends_on));
            out.insert("loopGroup".into(), Value::Null);
            out.insert("blocks".into(), Value::Array(blocks));
            out.insert(
                "fanOut".into(),
                match &node.kind {
                    NodeKind::ComposeFanOut { include, .. } => json!({ "workflow": include }),
                    _ => Value::Null,
                },
            );
            if let Some(display) = &node.display {
                out.insert("display".into(), display.clone());
            }
            Value::Object(out)
        })
        .collect()
}

/// The pack graph of one project, in the shape of the original `GET /api/packs/{pack}/graph`.
pub fn graph(pack: &Pack, wiring: &Wiring, context: &GraphContext) -> Value {
    // Legacy lists a pack's workflows by name, and reads the installed starts by file name.
    let mut names: Vec<String> = pack
        .workflows
        .iter()
        .map(|workflow| workflow.qualified.clone())
        .collect();
    names.sort();
    let declared = declared_arrows(pack, &wiring.bindings);
    let mut installed = installed_arrows(pack, &wiring.starts);
    installed.sort_by(|a, b| a.name.cmp(&b.name));

    // `graphArrows`: each declared arrow with the starts that realize it, then the starts no
    // binding declares.
    let mut arrows: Vec<Arrow> = Vec::new();
    let mut matched = vec![false; installed.len()];
    for arrow in declared {
        let files: Vec<usize> = (0..installed.len())
            .filter(|i| {
                installed[*i].from == arrow.from
                    && installed[*i].to == arrow.to
                    && installed[*i].linked == arrow.linked
            })
            .collect();
        let binding = Some((arrow.binding.clone(), arrow.problems.clone()));
        if files.is_empty() {
            arrows.push(Arrow {
                from: arrow.from,
                to: arrow.to,
                linked: arrow.linked,
                declared: binding,
                installed: None,
            });
            continue;
        }
        for index in files {
            matched[index] = true;
            arrows.push(Arrow {
                from: arrow.from.clone(),
                to: arrow.to.clone(),
                linked: installed[index].linked.clone(),
                declared: binding.clone(),
                installed: Some(index),
            });
        }
    }
    for (index, start) in installed
        .iter()
        .enumerate()
        .filter(|(index, _)| !matched[*index])
    {
        arrows.push(Arrow {
            from: start.from.clone(),
            to: start.to.clone(),
            linked: start.linked.clone(),
            declared: None,
            installed: Some(index),
        });
    }

    let started: Vec<&From> = arrows
        .iter()
        .filter(|arrow| arrow.installed.is_some())
        .map(|arrow| &arrow.from)
        .collect();
    let moves_item: Vec<&From> = installed
        .iter()
        .filter(|start| start.linked.is_null() && start.starts_step)
        .map(|start| &start.from)
        .filter(|from| matches!(from, From::Outcome { .. }))
        .collect();
    let entry_stages: Vec<String> = wiring
        .bindings
        .iter()
        .filter(|binding| binding.from_workflow().is_none())
        .map(|binding| pack.qualify(&binding.workflow))
        .collect();

    // `inFlowOrder`: stages in the order an item meets them.
    let led = |outcome_only: bool| -> Vec<String> {
        names
            .iter()
            .filter(|name| {
                !arrows.iter().any(|a| {
                    a.to == **name
                        && a.from.stage() != a.to
                        && (!outcome_only || matches!(a.from, From::Outcome { .. }))
                })
            })
            .cloned()
            .collect()
    };
    let next = |stage: &str, all: bool| -> Vec<String> {
        arrows
            .iter()
            .filter(|a| {
                a.from.stage() == stage
                    && matches!(a.from, From::Outcome { .. })
                    && (all || a.linked.is_null())
            })
            .map(|a| a.to.clone())
            .collect()
    };
    let mut order: Vec<String> = Vec::new();
    let walk = |root: String, all: bool, order: &mut Vec<String>| {
        let mut pending = std::collections::VecDeque::from([root]);
        while let Some(name) = pending.pop_front() {
            if order.contains(&name) || !names.contains(&name) {
                continue;
            }
            pending.extend(next(&name, all));
            order.push(name);
        }
    };
    let roots: Vec<String> = entry_stages
        .iter()
        .cloned()
        .chain(led(false))
        .chain(led(true))
        .collect();
    for root in roots {
        walk(root, false, &mut order);
    }
    for name in order.clone() {
        for follower in next(&name, true) {
            walk(follower, true, &mut order);
        }
    }
    for name in names.clone() {
        walk(name, true, &mut order);
    }

    let stage_json = |workflow: &Workflow| -> (bool, Value) {
        let name = &workflow.qualified;
        let entry = entry_stages.contains(name);
        let in_flow = entry
            || arrows
                .iter()
                .any(|a| a.from.stage() == name || &a.to == name);
        let returns = workflow.returns.as_ref();
        let outcome = workflow.declared_outcome().map(|declared| {
            let values: Vec<Value> = declared
                .values
                .iter()
                .map(|value| {
                    let from = From::Outcome { stage: name.clone(), outcome: value.clone() };
                    let ends = returns.is_some_and(|returns| returns.ends.contains(value));
                    let stops = !workflow.observes && !ends && !moves_item.contains(&&from);
                    let mut out = Map::new();
                    out.insert("value".into(), json!(value));
                    out.insert("startsNothing".into(), json!(!started.contains(&&from)));
                    out.insert("ends".into(), json!(ends));
                    out.insert("stops".into(), json!(stops));
                    if let Some(display) = workflow.display.as_ref().and_then(|d| d.get("outcomes")).and_then(|o| o.get(value)) {
                        out.insert("display".into(), display.clone());
                    }
                    Value::Object(out)
                })
                .collect();
            json!({ "field": declared.field, "form": if declared.is_enum { "enum" } else { "boolean" }, "values": values })
        });
        let options = returns.and_then(|returns| returns.options.as_ref()).map(|options| {
            let mut list: Vec<Value> = options.iter().map(|option| serde_json::to_value(option).unwrap_or_default()).collect();
            list.push(json!({ "id": "other", "label": "Other", "does": "None of these. The answer text says what to do instead." }));
            Value::Array(list)
        });
        let mut out = Map::new();
        out.insert("name".into(), json!(name));
        out.insert("workflow".into(), json!(workflow.name));
        out.insert("entry".into(), json!(entry));
        out.insert("roles".into(), roles(workflow));
        out.insert("inFlow".into(), json!(in_flow));
        out.insert(
            "returns".into(),
            json!(returns.map(|returns| returns.node.clone())),
        );
        out.insert("outcome".into(), outcome.unwrap_or(Value::Null));
        out.insert("observes".into(), json!(workflow.observes));
        out.insert(
            "asks".into(),
            json!(returns.is_some_and(|returns| returns.asks.is_some())),
        );
        out.insert(
            "waits".into(),
            json!(returns.is_some_and(|returns| returns.waits.is_some())),
        );
        out.insert("options".into(), options.unwrap_or(Value::Null));
        out.insert("nodes".into(), nodes_json(&workflow.nodes));
        if let Some(Value::Object(display)) = &workflow.display {
            let shown: Map<String, Value> = display
                .iter()
                .filter(|(key, _)| *key != "outcomes")
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            out.insert("display".into(), Value::Object(shown));
        }
        (in_flow, Value::Object(out))
    };
    let staged: Vec<(bool, &Workflow, Value)> = order
        .iter()
        .filter_map(|name| pack.workflow(name))
        .map(|workflow| {
            let (in_flow, json) = stage_json(workflow);
            (in_flow, workflow, json)
        })
        .collect();
    let in_flow: Vec<String> = staged
        .iter()
        .filter(|(in_flow, _, _)| *in_flow)
        .map(|(_, workflow, _)| workflow.name.clone())
        .collect();
    let stages: Vec<Value> = staged
        .iter()
        .filter(|(flow, _, _)| *flow)
        .chain(staged.iter().filter(|(flow, _, _)| !*flow))
        .map(|(_, _, json)| json.clone())
        .collect();

    // `fanOutBlocks`: each block a fan-out runs, once, with its own nodes.
    let mut blocks: Vec<&Workflow> = Vec::new();
    let mut queue: Vec<&Workflow> = pack.workflows.iter().collect();
    while !queue.is_empty() {
        let mut found = Vec::new();
        for workflow in queue {
            for node in &workflow.nodes {
                if let NodeKind::ComposeFanOut { include, .. } = &node.kind
                    && let Some(block) = pack.workflow(include).filter(|block| {
                        !blocks
                            .iter()
                            .any(|known| known.qualified == block.qualified)
                    })
                {
                    blocks.push(block);
                    found.push(block);
                }
            }
        }
        queue = found;
    }
    let fan_out_blocks: Vec<Value> = blocks
        .iter()
        .map(|block| json!({ "workflow": block.qualified, "nodes": nodes_json(&block.nodes) }))
        .collect();

    let arrows_json: Vec<Value> = arrows
        .iter()
        .map(|arrow| {
            json!({
                "from": arrow.from.json(),
                "to": arrow.to,
                "linked": arrow.linked,
                "active": arrow.installed.is_some(),
                "declared": arrow.declared.as_ref().map(|(binding, problems)| json!({ "binding": binding, "problems": problems })),
                "installed": arrow.installed.map(|index| {
                    let name = &installed[index].name;
                    json!({ "file": format!("{}/{name}.json", context.starts_dir), "sourceInstanceId": name, "problems": [] })
                }),
            })
        })
        .collect();
    let entries: Vec<Value> = wiring
        .bindings
        .iter()
        .filter(|binding| binding.from_workflow().is_none())
        .map(|binding| json!({ "binding": binding.id, "kind": binding.kind(), "stage": pack.qualify(&binding.workflow) }))
        .collect();

    // `packCapacity`: each slot the installed arrows use, with what the engine holds for it.
    let mut capacity: Vec<Value> = Vec::new();
    let mut resources: Vec<&str> = Vec::new();
    for start in &installed {
        if !resources.contains(&start.resource.as_str()) {
            resources.push(&start.resource);
        }
    }
    for resource in resources {
        let users: Vec<&Installed> = installed
            .iter()
            .filter(|start| start.resource == resource)
            .collect();
        let mut stages_of: Vec<&str> = Vec::new();
        for start in &users {
            if !stages_of.contains(&start.to.as_str()) {
                stages_of.push(&start.to);
            }
        }
        let slot = context.slots.iter().find(|slot| slot.resource == resource);
        capacity.push(json!({
            "resource": resource,
            "stages": stages_of,
            "declared": users.first().map(|start| start.capacity),
            "limit": slot.and_then(|slot| slot.limit),
            "held": slot.map_or(0, |slot| slot.held),
        }));
    }

    let (groups, document) = match &pack.document {
        None => (Vec::new(), Value::Null),
        Some(read) => {
            let (groups, group_problems) = check_groups(&read.groups, &in_flow);
            let exit = read.exit.as_ref().filter(|exit| in_flow.contains(exit));
            let mut problems = read.problems.clone();
            problems.extend(group_problems);
            problems.extend(ungrouped(&groups, &in_flow));
            if let (Some(named), None) = (&read.exit, exit) {
                problems.push(format!("exit '{named}' is not a stage of the pack's flow"));
            }
            problems.extend(read.warnings.iter().cloned());
            let mut out = Map::new();
            out.insert("path".into(), json!(read.path));
            out.insert("problems".into(), json!(problems));
            out.insert("text".into(), json!(read.text));
            if let Some(words) = &read.words {
                out.insert("words".into(), words.clone());
            }
            if let Some(exit) = exit {
                out.insert("exit".into(), json!(exit));
            }
            (groups, Value::Object(out))
        }
    };
    let settings: Vec<Value> = pack
        .settings
        .iter()
        .map(|setting| {
            json!({
                "name": setting.name,
                "description": setting.description,
                "type": setting.kind.as_str(),
                "default": setting.default,
                "value": wiring.settings.iter().find(|value| value.name == setting.name).and_then(|value| value.value.clone()),
            })
        })
        .collect();
    let discovery: Vec<Value> = pack
        .workflows
        .iter()
        .flat_map(|workflow| {
            workflow
                .problems
                .iter()
                .map(move |problem| json!({ "filename": workflow.file, "error": problem }))
        })
        .collect();

    let mut out = Map::new();
    out.insert("pack".into(), json!(pack.key));
    out.insert("entries".into(), Value::Array(entries));
    out.insert("stages".into(), Value::Array(stages));
    out.insert("arrows".into(), Value::Array(arrows_json));
    out.insert("fanOutBlocks".into(), Value::Array(fan_out_blocks));
    out.insert("discoveryErrors".into(), Value::Array(discovery));
    out.insert(
        "loaded".into(),
        json!([{ "source": context.source, "key": pack.key, "dir": context.dir }]),
    );
    out.insert("otherCopies".into(), json!([]));
    out.insert("document".into(), document);
    out.insert(
        "metricViews".into(),
        pack.metric_views.clone().unwrap_or(Value::Null),
    );
    out.insert(
        "groups".into(),
        serde_json::to_value(groups).unwrap_or_default(),
    );
    out.insert("settings".into(), Value::Array(settings));
    out.insert(
        "settingsFile".into(),
        json!({ "path": context.settings_file, "problems": context.settings_problems }),
    );
    out.insert("capacity".into(), Value::Array(capacity));
    Value::Object(out)
}
