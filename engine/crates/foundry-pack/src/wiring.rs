use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::binding::parse_binding;
use crate::model::{
    Binding, EventSelector, InputSource, ItemMapping, Limit, Linked, Overlap, Pack, ResourceScope,
    Settled, Trigger,
};
use crate::read::At;
use crate::settings::setting_value;

/// What an installation or one project changes in a pack's wiring.
///
/// The same shape serves `foundry.yaml` (what every project gets) and `projects/<name>.yaml`
/// (what one project adds); [`Overrides::merged`] lays the second over the first.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overrides {
    /// Values of pack settings, by setting name: what Legacy reads from a project's
    /// `.foundry/packs/<pack>.yaml`. Every run of the project reads them as `$INPUTS.<name>`.
    #[serde(default)]
    pub settings: Map<String, Value>,
    /// Per stage, inputs written into every start of that stage. They win over `settings`,
    /// as a start's inputs win over a project's settings file in Legacy.
    #[serde(default)]
    pub stages: BTreeMap<String, StageOverride>,
    /// Starts moved to another stage.
    #[serde(default)]
    pub routes: Vec<Route>,
    /// JSON merge patches on the pack's bindings, by binding id; `null` removes the binding.
    #[serde(default)]
    pub bindings: Map<String, Value>,
}

/// What every start of one stage receives.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageOverride {
    /// Literal inputs, by name: a policy document's path, a switch such as `land_gate`.
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
}

/// A start moved to another stage: after `after` ends with `outcome`, `to` starts instead of
/// the stage the pack names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Route {
    /// The stage whose end is watched, by short name.
    pub after: String,
    /// The outcome it ended with.
    pub outcome: String,
    /// The stage that starts, by short name.
    pub to: String,
    /// Only starts of this stage are moved; none means whichever stage the pack starts.
    #[serde(default)]
    pub from: Option<String>,
}

impl Overrides {
    /// These overrides with `over` laid on top: a project's over the installation's.
    pub fn merged(&self, over: &Overrides) -> Overrides {
        let mut out = self.clone();
        for (name, value) in &over.settings {
            out.settings.insert(name.clone(), value.clone());
        }
        for (stage, stage_override) in &over.stages {
            let inputs = &mut out.stages.entry(stage.clone()).or_default().inputs;
            inputs.extend(
                stage_override
                    .inputs
                    .iter()
                    .map(|(name, value)| (name.clone(), value.clone())),
            );
        }
        for route in &over.routes {
            out.routes.retain(|r| {
                !(r.after == route.after && r.outcome == route.outcome && r.from == route.from)
            });
            out.routes.push(route.clone());
        }
        for (id, patch) in &over.bindings {
            match out.bindings.get_mut(id) {
                Some(existing) if existing.is_object() && patch.is_object() => {
                    merge_patch(existing, patch)
                }
                _ => {
                    out.bindings.insert(id.clone(), patch.clone());
                }
            }
        }
        out
    }
}

/// RFC 7396: objects merge key by key, `null` removes a key, anything else replaces.
fn merge_patch(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let Some(map) = target.as_object_mut() else {
        return;
    };
    for (key, value) in patch {
        if value.is_null() {
            map.shift_remove(key);
        } else {
            merge_patch(map.entry(key.clone()).or_insert(Value::Null), value);
        }
    }
}

/// The repository a pack is wired for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// The forge host (`github.com`).
    pub host: String,
    /// The repository path on that host (`owner/name`).
    pub path: String,
}

/// What starts one start.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StartTrigger {
    /// The operator or a command fires it.
    Fire,
    /// A forge event.
    Event(EventSelector),
    /// A run of `workflow` ended with `outcome`.
    RunEnded {
        /// The workflow whose end is watched, qualified.
        workflow: String,
        /// The one outcome this start answers.
        outcome: String,
        /// Whether the start continues in the ended run's checkout.
        checkout: bool,
        /// Set when the start is on linked items.
        linked: Option<Linked>,
    },
    /// The asks a run of `workflow` left were settled.
    AsksSettled {
        /// The workflow whose asks are watched, qualified.
        workflow: String,
        /// Which way of settling counts.
        settled: Settled,
        /// The one answered option this start answers; none means any.
        option: Option<String>,
        /// Whether the start continues in the asking run's checkout.
        checkout: bool,
    },
}

/// One start the engine watches: what Legacy holds as one trigger file.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Start {
    /// The name Legacy gives the start (its `sourceInstanceId`), stable across restarts.
    pub name: String,
    /// The binding it comes from.
    pub binding: String,
    /// The stage it starts, qualified, after routes.
    pub workflow: String,
    /// The slot it takes: `<pack key>:<host>/<path>:<resource>`.
    pub resource: String,
    /// How many runs the slot holds.
    pub capacity: u32,
    /// What happens when the slot is full.
    pub overlap: Overlap,
    /// What starts it.
    pub trigger: StartTrigger,
    /// The started run's inputs and where each comes from: the binding's, then the stage's
    /// literal inputs from the overrides.
    pub inputs: Vec<(String, InputSource)>,
    /// The cap on starts per item; `reset_on` is qualified.
    pub limit: Option<Limit>,
    /// How an event or a fired start names its item.
    pub item: Option<ItemMapping>,
    /// Whether a route moved it away from the stage the pack names.
    pub rerouted: bool,
}

/// A pack setting and the value the project gives it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SettingValue {
    /// The setting's name.
    pub name: String,
    /// The project's value, as text; none when the project sets none.
    pub value: Option<String>,
    /// The pack's default; none when it declares none.
    pub default: Option<String>,
}

/// A pack wired for one project.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Wiring {
    /// The project.
    pub project: Project,
    /// Every pack setting with the project's value.
    pub settings: Vec<SettingValue>,
    /// The pack's bindings after the overrides' patches: what the graph calls declared.
    pub bindings: Vec<Binding>,
    /// The starts the engine watches.
    pub starts: Vec<Start>,
    /// What in the overrides could not be applied.
    pub problems: Vec<String>,
}

impl Wiring {
    /// The settings every run of the project starts with: the project's value, else the
    /// pack's default. A start's own inputs are laid over these.
    pub fn run_settings(&self) -> Map<String, Value> {
        self.settings
            .iter()
            .filter_map(|setting| {
                setting
                    .value
                    .clone()
                    .or_else(|| setting.default.clone())
                    .map(|value| (setting.name.clone(), json!(value)))
            })
            .collect()
    }
}

/// The name of a start, exactly as `bindingName` in the original `pack.ts` computes it, so a start
/// keeps the identity it has under Legacy.
pub fn start_name(pack_key: &str, project: &Project, binding: &str, value: Option<&str>) -> String {
    let mut identity = vec![
        json!(pack_key),
        json!(project.host),
        json!(project.path),
        json!(binding),
    ];
    identity.extend(value.map(|value| json!(value)));
    let digest = Sha256::digest(crate::json::stringify(&Value::Array(identity)).as_bytes());
    let hex: String = digest
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let mut readable = vec![
        pack_key.to_string(),
        project.path.replace('/', "-"),
        binding.to_string(),
    ];
    if let Some(value) = value {
        let mut slug = String::new();
        for c in value.to_lowercase().chars() {
            if c.is_ascii_lowercase() || c.is_ascii_digit() {
                slug.push(c);
            } else if !slug.ends_with('-') {
                slug.push('-');
            }
        }
        let slug = slug.strip_prefix('-').unwrap_or(&slug);
        let slug = slug.strip_suffix('-').unwrap_or(slug);
        if !slug.is_empty() {
            readable.push(slug.to_string());
        }
    }
    format!("{}-{hex}", readable.join("-"))
}

/// Wires a pack for one project.
pub fn wire(pack: &Pack, project: &Project, overrides: &Overrides) -> Wiring {
    let mut problems = Vec::new();

    let mut settings = Vec::new();
    for setting in &pack.settings {
        let value = overrides.settings.get(&setting.name).and_then(|raw| {
            match setting_value(setting, raw) {
                Ok(value) => Some(value),
                Err(problem) => {
                    problems.push(format!("setting '{}' {problem}", setting.name));
                    None
                }
            }
        });
        settings.push(SettingValue {
            name: setting.name.clone(),
            value,
            default: setting.default.clone(),
        });
    }
    for name in overrides
        .settings
        .keys()
        .filter(|name| pack.setting(name).is_none())
    {
        problems.push(format!(
            "setting '{name}' is not a setting of pack '{}'",
            pack.key
        ));
    }

    let mut bindings = pack.bindings.clone();
    let file = Path::new("overrides");
    for (id, patch) in &overrides.bindings {
        let position = bindings.iter().position(|binding| &binding.id == id);
        if patch.is_null() {
            match position {
                Some(index) => drop(bindings.remove(index)),
                None => problems.push(format!(
                    "bindings.{id}: the pack has no binding '{id}' to remove"
                )),
            }
            continue;
        }
        let mut raw = position.map_or(Value::Null, |index| bindings[index].raw.clone());
        merge_patch(&mut raw, patch);
        match (
            parse_binding(id, &raw, &At::new(file, format!("bindings.{id}"))),
            position,
        ) {
            (Ok(binding), Some(index)) => bindings[index] = binding,
            (Ok(binding), None) => bindings.push(binding),
            (Err(error), _) => problems.push(error.to_string()),
        }
    }

    let scope = format!("{}/{}", project.host, project.path);
    let mut starts = Vec::new();
    for binding in &bindings {
        // A host-scoped slot is counted per forge host; Legacy names it by its host id.
        let owner = if binding.resource_scope == ResourceScope::Host {
            project.host.clone()
        } else {
            scope.clone()
        };
        let inputs: Vec<(String, InputSource)> = binding
            .inputs
            .iter()
            .map(|(name, source)| match source {
                InputSource::Repo(field) => (
                    name.clone(),
                    InputSource::Literal(if field == "host" {
                        project.host.clone()
                    } else {
                        project.path.clone()
                    }),
                ),
                other => (name.clone(), other.clone()),
            })
            .collect();
        let start = |value: Option<&str>, trigger: StartTrigger| Start {
            name: start_name(&pack.key, project, &binding.id, value),
            binding: binding.id.clone(),
            workflow: pack.qualify(&binding.workflow),
            resource: format!("{}:{owner}:{}", pack.key, binding.resource),
            capacity: binding.capacity,
            overlap: binding.overlap,
            trigger,
            inputs: inputs.clone(),
            limit: binding.limit.as_ref().map(|limit| Limit {
                starts: limit.starts,
                reset_on: limit.reset_on.as_ref().map(|w| pack.qualify(w)),
            }),
            item: binding.item.clone(),
            rerouted: false,
        };
        match &binding.trigger {
            Trigger::Fire => starts.push(start(None, StartTrigger::Fire)),
            Trigger::Event(selector) => {
                starts.push(start(None, StartTrigger::Event(selector.clone())))
            }
            Trigger::RunEnded {
                workflow,
                outcomes,
                checkout,
                linked,
            } => {
                for outcome in outcomes {
                    starts.push(start(
                        Some(outcome),
                        StartTrigger::RunEnded {
                            workflow: pack.qualify(workflow),
                            outcome: outcome.clone(),
                            checkout: *checkout,
                            linked: linked.clone(),
                        },
                    ));
                }
            }
            Trigger::AsksSettled {
                workflow,
                settled,
                options,
                checkout,
            } => {
                let each: Vec<Option<&String>> = if options.is_empty() {
                    vec![None]
                } else {
                    options.iter().map(Some).collect()
                };
                for option in each {
                    starts.push(start(
                        option.map(String::as_str),
                        StartTrigger::AsksSettled {
                            workflow: pack.qualify(workflow),
                            settled: *settled,
                            option: option.cloned(),
                            checkout: *checkout,
                        },
                    ));
                }
            }
        }
    }

    let short = |qualified: &str| {
        qualified
            .rsplit(':')
            .next()
            .unwrap_or(qualified)
            .to_string()
    };
    for route in &overrides.routes {
        if pack.workflow(&route.to).is_none() {
            problems.push(format!(
                "route after '{}' ends '{}': the pack has no stage '{}'",
                route.after, route.outcome, route.to
            ));
            continue;
        }
        let mut moved = false;
        for start in &mut starts {
            let StartTrigger::RunEnded {
                workflow, outcome, ..
            } = &start.trigger
            else {
                continue;
            };
            let stage = short(&start.workflow);
            let wanted = short(workflow) == route.after
                && *outcome == route.outcome
                && route.from.as_ref().is_none_or(|from| *from == stage);
            if !wanted {
                continue;
            }
            moved = true;
            if stage != route.to {
                // The slot follows the stage, as the factory's script moved the resource suffix.
                if let Some(base) = start.resource.strip_suffix(&format!(":{stage}")) {
                    start.resource = format!("{base}:{}", route.to);
                }
                start.workflow = pack.qualify(&route.to);
                start.rerouted = true;
            }
        }
        if !moved {
            problems.push(format!(
                "route after '{}' ends '{}': no binding of the pack starts there",
                route.after, route.outcome
            ));
        }
    }

    for (stage, stage_override) in &overrides.stages {
        if pack.workflow(stage).is_none() {
            problems.push(format!("stages.{stage}: the pack has no stage '{stage}'"));
            continue;
        }
        for start in starts
            .iter_mut()
            .filter(|start| short(&start.workflow) == *stage)
        {
            for (name, value) in &stage_override.inputs {
                start.inputs.retain(|(existing, _)| existing != name);
                start
                    .inputs
                    .push((name.clone(), InputSource::Literal(value.clone())));
            }
        }
    }

    Wiring {
        project: project.clone(),
        settings,
        bindings,
        starts,
        problems,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_patch_replaces_and_removes() {
        let mut target = json!({ "workflow": "order", "event": { "kind": "label.changed", "actions": ["added"] }, "capacity": 3 });
        merge_patch(
            &mut target,
            &json!({ "event": { "actions": ["removed"] }, "capacity": null }),
        );
        assert_eq!(
            target,
            json!({ "workflow": "order", "event": { "kind": "label.changed", "actions": ["removed"] } })
        );
    }

    #[test]
    fn a_projects_overrides_lie_over_the_installations() {
        let base: Overrides = serde_json::from_value(json!({
            "settings": { "ci": "forge" },
            "stages": { "landgate": { "inputs": { "land_gate": "shadow", "land_policy": "/policy/land.md" } } },
            "routes": [{ "after": "catchup", "outcome": "changed", "to": "stage-check" }]
        }))
        .unwrap_or_default();
        let project: Overrides = serde_json::from_value(json!({
            "settings": { "ci": "none" },
            "stages": { "landgate": { "inputs": { "land_gate": "policy" } } },
            "routes": [{ "after": "catchup", "outcome": "changed", "to": "stage-host" }]
        }))
        .unwrap_or_default();
        let merged = base.merged(&project);
        assert_eq!(merged.settings["ci"], json!("none"));
        assert_eq!(merged.stages["landgate"].inputs["land_gate"], "policy");
        assert_eq!(
            merged.stages["landgate"].inputs["land_policy"],
            "/policy/land.md"
        );
        assert_eq!(merged.routes.len(), 1);
        assert_eq!(merged.routes[0].to, "stage-host");
    }

    // The digest is checked against `shasum -a 256` of the same JSON text, computed apart.
    #[test]
    fn a_start_is_named_as_foundry_names_it() {
        let project = Project {
            host: "github.com".to_string(),
            path: "example/app".to_string(),
        };
        assert_eq!(
            start_name("acme.pack", &project, "plan-after-link", Some("place")),
            "acme.pack-example-app-plan-after-link-place-c60d7ae8ff2f"
        );
        assert_eq!(
            start_name("acme.pack", &project, "order", None),
            "acme.pack-example-app-order-08c2589c040a"
        );
        assert!(
            start_name("acme.pack", &project, "x", Some("Built_For Host!"))
                .starts_with("acme.pack-example-app-x-built-for-host-")
        );
    }
}
