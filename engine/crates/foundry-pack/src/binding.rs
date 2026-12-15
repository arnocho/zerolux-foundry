use serde_json::{Map, Value};

use crate::error::LoadError;
use crate::model::{
    Binding, EventSelector, InputSource, ItemMapping, Limit, Linked, Overlap, Predicate,
    ResourceScope, Settled, Trigger,
};
use crate::read::{self, At};

const COMMON_KEYS: [&str; 8] = [
    "workflow",
    "resource",
    "resource_scope",
    "capacity",
    "overlap",
    "isolation",
    "inputs",
    "limit",
];
const START_KEYS: [&str; 4] = ["schedule", "event", "run_ended", "asks_settled"];

/// Reads every binding of the pack file, in file order.
pub(crate) fn parse_bindings(
    declared: Option<&Map<String, Value>>,
    at: &At,
) -> Result<Vec<Binding>, LoadError> {
    declared
        .into_iter()
        .flatten()
        .map(|(id, raw)| parse_binding(id, raw, &at.child(id)))
        .collect()
}

/// Reads one binding. Also used to read a binding again after an override patched it.
pub(crate) fn parse_binding(id: &str, raw: &Value, at: &At) -> Result<Binding, LoadError> {
    if !read::is_binding_name(id) {
        return Err(at.error(format!(
            "binding '{id}' is not a valid id: use lowercase letters, digits and hyphens"
        )));
    }
    let Some(map) = raw.as_object() else {
        return Err(at.error(format!("binding '{id}' must be a mapping")));
    };
    let starts: Vec<&str> = START_KEYS
        .iter()
        .copied()
        .filter(|key| map.contains_key(*key))
        .collect();
    if starts.len() > 1 {
        return Err(at.error(format!(
            "binding '{id}' must set at most one of 'schedule', 'event', 'run_ended' and 'asks_settled'"
        )));
    }
    let extra: &[&str] = match starts.first().copied() {
        Some("schedule") => {
            return Err(at
                .child("schedule")
                .error("timer bindings are not supported by this engine"));
        }
        Some("event") => &["event", "item", "wake"],
        Some("run_ended") => &["run_ended"],
        Some("asks_settled") => &["asks_settled", "grants"],
        _ => &["item"],
    };
    let allowed: Vec<&str> = COMMON_KEYS.iter().chain(extra.iter()).copied().collect();
    read::only_keys(map, &allowed, at)?;
    for unsupported in ["wake", "grants"] {
        if map.contains_key(unsupported) {
            return Err(at
                .child(unsupported)
                .error("not supported by this engine: the pack it runs does not use it"));
        }
    }
    if let Some(isolation) = read::get(map, "isolation")
        && isolation.get("kind").and_then(Value::as_str) != Some("default")
    {
        return Err(at
            .child("isolation")
            .error("only the default isolation is supported by this engine"));
    }

    let required = |name: &str| {
        map.get(name)
            .filter(|v| !v.is_null())
            .ok_or_else(|| at.child(name).error("is required"))
    };
    let workflow = read::non_empty(required("workflow")?, &at.child("workflow"))?;
    let resource = read::string(required("resource")?, &at.child("resource"))?;
    if !read::is_binding_name(&resource) {
        return Err(at
            .child("resource")
            .error("must be lowercase letters, digits and hyphens"));
    }
    let resource_scope = match read::get(map, "resource_scope") {
        None => ResourceScope::Repo,
        Some(value) => match read::string(value, &at.child("resource_scope"))?.as_str() {
            "repo" => ResourceScope::Repo,
            "host" => ResourceScope::Host,
            other => {
                return Err(at
                    .child("resource_scope")
                    .error(format!("must be repo or host, got '{other}'")));
            }
        },
    };
    let capacity = match read::get(map, "capacity") {
        None => 1,
        Some(value) => read::positive(value, &at.child("capacity"))?,
    };
    let overlap = match read::string(required("overlap")?, &at.child("overlap"))?.as_str() {
        "skip" => Overlap::Skip,
        "queue" => Overlap::Queue,
        other => {
            return Err(at
                .child("overlap")
                .error(format!("must be skip or queue, got '{other}'")));
        }
    };
    let limit = read::get(map, "limit")
        .map(|value| parse_limit(value, &at.child("limit")))
        .transpose()?;
    let item = read::get(map, "item")
        .map(|value| parse_item(value, &at.child("item")))
        .transpose()?;
    let trigger = match starts.first().copied() {
        Some("event") => Trigger::Event(parse_event(&map["event"], &at.child("event"))?),
        Some("run_ended") => parse_run_ended(&map["run_ended"], &at.child("run_ended"))?,
        Some("asks_settled") => {
            parse_asks_settled(&map["asks_settled"], &at.child("asks_settled"))?
        }
        _ => Trigger::Fire,
    };
    let mut inputs = Vec::new();
    if let Some(value) = read::get(map, "inputs") {
        let here = at.child("inputs");
        for (name, source) in read::object(value, &here)? {
            if name.is_empty() {
                return Err(here.error("an input name must not be empty"));
            }
            let source = parse_source(source, &here.child(name))?;
            if let Some(problem) = source_problem(&trigger, &source) {
                return Err(here
                    .child(name)
                    .error(format!("binding '{id}' input '{name}' {problem}")));
            }
            inputs.push((name.clone(), source));
        }
    }
    if let Trigger::RunEnded {
        linked: Some(_),
        checkout: true,
        ..
    } = &trigger
    {
        return Err(at
            .child("run_ended.checkout")
            .error("A linked start takes no checkout: the ended run left it for its own item"));
    }
    Ok(Binding {
        id: id.to_string(),
        workflow,
        resource,
        resource_scope,
        capacity,
        overlap,
        inputs,
        limit,
        item,
        trigger,
        raw: raw.clone(),
    })
}

fn parse_limit(value: &Value, at: &At) -> Result<Limit, LoadError> {
    let map = read::object(value, at)?;
    read::only_keys(map, &["starts", "reset_on"], at)?;
    let starts = map
        .get("starts")
        .ok_or_else(|| at.child("starts").error("is required"))?;
    Ok(Limit {
        starts: read::positive(starts, &at.child("starts"))?,
        reset_on: read::get(map, "reset_on")
            .map(|v| read::non_empty(v, &at.child("reset_on")))
            .transpose()?,
    })
}

fn parse_item(value: &Value, at: &At) -> Result<ItemMapping, LoadError> {
    let map = read::object(value, at)?;
    read::only_keys(map, &["field", "prefix"], at)?;
    let field = map
        .get("field")
        .ok_or_else(|| at.child("field").error("is required"))?;
    Ok(ItemMapping {
        field: read::non_empty(field, &at.child("field"))?,
        prefix: read::get(map, "prefix")
            .map(|v| read::non_empty(v, &at.child("prefix")))
            .transpose()?,
    })
}

fn parse_event(value: &Value, at: &At) -> Result<EventSelector, LoadError> {
    let map = read::object(value, at)?;
    if map.contains_key("repository") {
        return Err(at
            .child("repository")
            .error("must not name 'repository'; the operator supplies it"));
    }
    read::only_keys(map, &["kind", "actions", "predicates", "subject"], at)?;
    let kind = map
        .get("kind")
        .ok_or_else(|| at.child("kind").error("is required"))?;
    let actions = map
        .get("actions")
        .ok_or_else(|| at.child("actions").error("is required"))?;
    let actions = read::string_list(actions, &at.child("actions"))?;
    if actions.is_empty() {
        return Err(at.child("actions").error("must name at least one action"));
    }
    let mut predicates = Vec::new();
    if let Some(list) = read::get(map, "predicates") {
        let here = at.child("predicates");
        for (index, entry) in read::list(list, &here)?.iter().enumerate() {
            let here = here.index(index);
            let entry = read::object(entry, &here)?;
            read::only_keys(entry, &["field", "equals", "in"], &here)?;
            let field = entry
                .get("field")
                .ok_or_else(|| here.child("field").error("is required"))?;
            let any_of = match (entry.get("equals"), entry.get("in")) {
                (Some(value), None) => vec![value.clone()],
                (None, Some(values)) => read::list(values, &here.child("in"))?.clone(),
                _ => return Err(here.error("a predicate sets exactly one of 'equals' and 'in'")),
            };
            predicates.push(Predicate {
                field: read::non_empty(field, &here.child("field"))?,
                any_of,
            });
        }
    }
    Ok(EventSelector {
        kind: read::non_empty(kind, &at.child("kind"))?,
        actions,
        predicates,
        raw: value.clone(),
    })
}

/// One name or a list of distinct names.
fn one_or_distinct(value: &Value, at: &At, plural: &str) -> Result<Vec<String>, LoadError> {
    match value {
        Value::String(one) => Ok(vec![one.clone()]),
        Value::Array(_) => {
            let values = read::string_list(value, at)?;
            if values.is_empty() {
                return Err(at.error(format!("must name at least one of the {plural}")));
            }
            let distinct = values
                .iter()
                .enumerate()
                .all(|(index, v)| !values[..index].contains(v));
            if distinct {
                Ok(values)
            } else {
                Err(at.error(format!("{plural} must be distinct")))
            }
        }
        other => Err(at.error(format!(
            "must be a name or a list of names, got {}",
            read::describe(other)
        ))),
    }
}

fn parse_run_ended(value: &Value, at: &At) -> Result<Trigger, LoadError> {
    let map = read::object(value, at)?;
    read::only_keys(map, &["workflow", "outcome", "checkout", "linked"], at)?;
    let workflow = map
        .get("workflow")
        .ok_or_else(|| at.child("workflow").error("is required"))?;
    let outcome = map
        .get("outcome")
        .ok_or_else(|| at.child("outcome").error("is required"))?;
    let checkout = match read::get(map, "checkout") {
        None => false,
        Some(value) if value.as_str() == Some("ended-run") => true,
        Some(other) => {
            return Err(at
                .child("checkout")
                .error(format!("must be ended-run, got {}", read::describe(other))));
        }
    };
    let linked = match read::get(map, "linked") {
        None => None,
        Some(value) => {
            let here = at.child("linked");
            let linked = read::object(value, &here)?;
            read::only_keys(linked, &["kind", "holder", "items"], &here)?;
            let kind = read::string(
                linked.get("kind").unwrap_or(&Value::Null),
                &here.child("kind"),
            )?;
            if !["depends_on", "part_of", "duplicate_of"].contains(&kind.as_str()) {
                return Err(here.child("kind").error(format!(
                    "must be depends_on, part_of or duplicate_of, got '{kind}'"
                )));
            }
            let holder = read::string(
                linked.get("holder").unwrap_or(&Value::Null),
                &here.child("holder"),
            )?;
            if holder != "from" && holder != "to" {
                return Err(here
                    .child("holder")
                    .error(format!("must be from or to, got '{holder}'")));
            }
            let items = read::get(linked, "items")
                .map(|v| read::string(v, &here.child("items")))
                .transpose()?;
            if items
                .as_deref()
                .is_some_and(|pointer| !read::is_json_pointer(pointer))
            {
                return Err(here.child("items").error("Invalid JSON Pointer"));
            }
            Some(Linked {
                kind,
                holder,
                items,
            })
        }
    };
    Ok(Trigger::RunEnded {
        workflow: read::non_empty(workflow, &at.child("workflow"))?,
        outcomes: one_or_distinct(outcome, &at.child("outcome"), "outcomes")?,
        checkout,
        linked,
    })
}

fn parse_asks_settled(value: &Value, at: &At) -> Result<Trigger, LoadError> {
    let map = read::object(value, at)?;
    read::only_keys(map, &["workflow", "settled", "option", "checkout"], at)?;
    let workflow = map
        .get("workflow")
        .ok_or_else(|| at.child("workflow").error("is required"))?;
    let settled = map
        .get("settled")
        .ok_or_else(|| at.child("settled").error("is required"))?;
    let settled = match read::string(settled, &at.child("settled"))?.as_str() {
        "answered" => Settled::Answered,
        "withdrawn" => Settled::Withdrawn,
        "any" => Settled::Any,
        other => {
            return Err(at
                .child("settled")
                .error(format!("must be answered, withdrawn or any, got '{other}'")));
        }
    };
    let options = match read::get(map, "option") {
        None => Vec::new(),
        Some(value) => {
            let here = at.child("option");
            let options = one_or_distinct(value, &here, "options")?;
            if let Some(bad) = options.iter().find(|id| !read::is_kebab(id)) {
                return Err(here.error(format!(
                    "'{bad}' is not an option id: kebab-case, one token"
                )));
            }
            if settled != Settled::Answered {
                return Err(
                    here.error("option selects on an answer, so it takes settled: answered")
                );
            }
            options
        }
    };
    let checkout = match read::get(map, "checkout") {
        None => false,
        Some(value) if value.as_str() == Some("asking-run") => true,
        Some(other) => {
            return Err(at
                .child("checkout")
                .error(format!("must be asking-run, got {}", read::describe(other))));
        }
    };
    Ok(Trigger::AsksSettled {
        workflow: read::non_empty(workflow, &at.child("workflow"))?,
        settled,
        options,
        checkout,
    })
}

fn parse_source(value: &Value, at: &At) -> Result<InputSource, LoadError> {
    let map = match value {
        Value::String(text) => return Ok(InputSource::Literal(text.clone())),
        Value::Object(map) if map.len() == 1 => map,
        other => {
            return Err(at.error(format!(
                "must be a string or one source such as {{ result: /path }}, got {}; quote a literal in YAML",
                read::describe(other)
            )));
        }
    };
    let Some((key, inner)) = map.iter().next() else {
        return Err(at.error("must name one source"));
    };
    let here = at.child(key);
    match key.as_str() {
        "result" | "entry" => {
            let pointer = read::string(inner, &here)?;
            if !read::is_json_pointer(&pointer) {
                return Err(here.error("Invalid JSON Pointer"));
            }
            Ok(if key == "result" {
                InputSource::Result(pointer)
            } else {
                InputSource::Entry(pointer)
            })
        }
        "input" => Ok(InputSource::Input(read::non_empty(inner, &here)?)),
        "event" => Ok(InputSource::Event(read::non_empty(inner, &here)?)),
        "answers" if inner.as_bool() == Some(true) => Ok(InputSource::Answers),
        "answers" => Err(here.error("must be true")),
        "item" => match inner.as_str() {
            Some("key") => Ok(InputSource::ItemKey),
            Some("answers") => Ok(InputSource::ItemAnswers),
            _ => Err(here.error(format!(
                "must be key or answers, got {}",
                read::describe(inner)
            ))),
        },
        "repo" => match inner.as_str() {
            Some(field @ ("host" | "path")) => Ok(InputSource::Repo(field.to_string())),
            _ => Err(here.error(format!(
                "must be host or path, got {}",
                read::describe(inner)
            ))),
        },
        "binding" | "wait" => {
            Err(here.error("not supported by this engine: the pack it runs does not use it"))
        }
        _ => Err(here.error("unknown input source")),
    }
}

/// Why a binding of this kind cannot read that source, in the original words (`inputProblem`).
fn source_problem(trigger: &Trigger, source: &InputSource) -> Option<&'static str> {
    let run_ended = matches!(trigger, Trigger::RunEnded { .. });
    let asks_settled = matches!(trigger, Trigger::AsksSettled { .. });
    let linked = match trigger {
        Trigger::RunEnded { linked, .. } => linked.as_ref(),
        _ => None,
    };
    match source {
        InputSource::Literal(_) | InputSource::Repo(_) => None,
        InputSource::Event(_) => (!matches!(trigger, Trigger::Event(_)))
            .then_some("reads an event field, but only an event binding has an event"),
        InputSource::Answers => {
            (!asks_settled).then_some("reads the settled answers, but only an asks-settled binding has them")
        }
        InputSource::ItemAnswers => {
            if !run_ended && !asks_settled {
                Some("reads the item's answers, but only a run-ended, asks-settled or wake binding starts on an item that has them")
            } else if linked.is_some() {
                Some("reads the item's answers, but a linked start is on a holder item; read them in the started stage")
            } else {
                None
            }
        }
        InputSource::Entry(_) => (!linked.is_some_and(|l| l.items.is_some())).then_some(
            "reads a linked entry, but only a run-ended binding with linked.items has one per started item",
        ),
        InputSource::ItemKey => {
            (!run_ended).then_some("reads the ended run's item key, but only a run-ended binding has one")
        }
        InputSource::Result(_) | InputSource::Input(_) => (!run_ended && !asks_settled).then_some(
            "reads the ended run, but only a run-ended or asks-settled binding has a run to read",
        ),
    }
}
