use crate::value::Json;

/// The three tiers, in the order their names are reserved.
const TIER_NAMES: [&str; 3] = ["small", "medium", "large"];

/// Supported command providers.
pub const CODEX_PROVIDER: &str = "codex";
/// Original command provider.
pub const CLAUDE_PROVIDER: &str = "claude";

/// What an alias or a tier stands for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelPreset {
    /// The provider that runs the model.
    pub provider: String,
    /// The model id or family alias the provider understands (`opus`, `sonnet`, a full id).
    pub model: String,
    /// The reasoning effort the preset asks for, when it names one.
    pub effort: Option<String>,
}

impl ModelPreset {
    /// A Claude preset for `model`.
    pub fn claude(model: impl Into<String>) -> Self {
        Self {
            provider: CLAUDE_PROVIDER.to_owned(),
            model: model.into(),
            effort: None,
        }
    }
}

/// A `model:` value as a workflow writes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelRef {
    /// One reference: a model id, a tier or an alias.
    One(String),
    /// A preference list: its first alias the installation defines, else its last entry.
    List(Vec<String>),
}

impl ModelRef {
    /// Read a `model:` value: a string or a non-empty list of strings.
    pub fn from_json(value: &Json) -> Option<ModelRef> {
        match value {
            Json::String(text) => Some(ModelRef::One(text.clone())),
            Json::Array(items) if !items.is_empty() => items
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .map(ModelRef::List),
            _ => None,
        }
    }
}

/// A model reference that cannot be resolved. The node fails as `config` before any call.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ModelError(pub String);

/// The model a node will run on, and where the choice came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedModel {
    /// Driver selected by the installation preset.
    pub provider: String,
    /// The value passed to `--model`.
    pub model: String,
    /// The effort the preset names, when it names one.
    pub effort: Option<String>,
    /// The reference that was selected, as written (`@judge`, `medium`, `opus`).
    pub reference: String,
    /// The tier that answered, when the reference was a tier (after fallback).
    pub tier: Option<String>,
}

/// Aliases and tiers of one installation, layered over the built-in tier defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelProfile {
    /// Tier and alias presets by name, in the order they were defined.
    presets: Vec<(String, ModelPreset)>,
}

impl Default for ModelProfile {
    fn default() -> Self {
        Self::new()
    }
}

impl ModelProfile {
    /// The built-in profile: Claude's tier defaults and no alias.
    pub fn new() -> Self {
        Self {
            presets: vec![
                ("small".to_owned(), ModelPreset::claude("haiku")),
                ("medium".to_owned(), ModelPreset::claude("sonnet")),
                ("large".to_owned(), ModelPreset::claude("opus")),
            ],
        }
    }

    /// Read a run configuration (`aliases:` and `tiers:` maps, the format of the factory's
    /// `factory-run-config.yaml`) over the built-in defaults. An entry is a preset object
    /// (`{ provider, model, effort? }`) or a bare model id.
    pub fn from_run_config(config: &Json) -> Result<Self, ModelError> {
        let mut profile = Self::new();
        if let Some(tiers) = config.get("tiers").and_then(Json::as_object) {
            for (name, entry) in tiers {
                profile.set_tier(name, read_preset(name, entry)?)?;
            }
        }
        if let Some(aliases) = config.get("aliases").and_then(Json::as_object) {
            for (name, entry) in aliases {
                profile.set_alias(name, read_preset(name, entry)?)?;
            }
        }
        Ok(profile)
    }

    /// Bind a tier to a preset.
    pub fn set_tier(&mut self, name: &str, preset: ModelPreset) -> Result<(), ModelError> {
        if !TIER_NAMES.contains(&name) {
            return Err(ModelError(format!(
                "Tier name '{name}' is invalid. Supported tiers: {}.",
                TIER_NAMES.join(", ")
            )));
        }
        self.set(name, preset)
    }

    /// Bind a role alias to a preset. Its name starts with `@`; tier names are reserved.
    pub fn set_alias(&mut self, name: &str, preset: ModelPreset) -> Result<(), ModelError> {
        if !name.starts_with('@') || name.len() == 1 {
            return Err(ModelError(format!(
                "Alias name '{name}' is invalid. A custom alias starts with '@'; tier names ({}) are reserved.",
                TIER_NAMES.join(", ")
            )));
        }
        self.set(name, preset)
    }

    fn set(&mut self, name: &str, preset: ModelPreset) -> Result<(), ModelError> {
        if !matches!(preset.provider.as_str(), CLAUDE_PROVIDER | CODEX_PROVIDER) {
            return Err(ModelError(format!(
                "'{name}' names provider '{}', expected '{CLAUDE_PROVIDER}' or '{CODEX_PROVIDER}'.",
                preset.provider
            )));
        }
        match self.presets.iter_mut().find(|(key, _)| key == name) {
            Some(entry) => entry.1 = preset,
            None => self.presets.push((name.to_owned(), preset)),
        }
        Ok(())
    }

    fn preset(&self, name: &str) -> Option<&ModelPreset> {
        self.presets
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, preset)| preset)
    }

    /// The one reference a `model:` value selects: a string is itself; a list selects its
    /// first `@alias` this profile defines, else its final entry.
    pub fn select<'a>(&self, reference: &'a ModelRef) -> Option<&'a str> {
        match reference {
            ModelRef::One(text) => Some(text),
            ModelRef::List(entries) => entries
                .iter()
                .find(|entry| entry.starts_with('@') && self.preset(entry).is_some())
                .or(entries.last())
                .map(String::as_str),
        }
    }

    /// Resolve one reference: a tier through its fallback chain, an alias through the
    /// profile (unknown aliases fail), anything else as a literal model id.
    pub fn resolve(&self, reference: &str) -> Result<ResolvedModel, ModelError> {
        if TIER_NAMES.contains(&reference) {
            let chain: [&str; 3] = match reference {
                "large" => ["large", "medium", "small"],
                // Prefer the over-capable side when the tier itself is missing.
                "medium" => ["medium", "large", "small"],
                _ => ["small", "medium", "large"],
            };
            for candidate in chain {
                if let Some(preset) = self.preset(candidate) {
                    return Ok(ResolvedModel {
                        provider: preset.provider.clone(),
                        model: preset.model.clone(),
                        effort: preset.effort.clone(),
                        reference: reference.to_owned(),
                        tier: Some(candidate.to_owned()),
                    });
                }
            }
            return Err(ModelError(format!(
                "Tier '{reference}' has no configured preset and no built-in default for provider '{CLAUDE_PROVIDER}'."
            )));
        }
        if reference.starts_with('@') {
            return match self.preset(reference) {
                Some(preset) => Ok(ResolvedModel {
                    provider: preset.provider.clone(),
                    model: preset.model.clone(),
                    effort: preset.effort.clone(),
                    reference: reference.to_owned(),
                    tier: None,
                }),
                None => {
                    let defined: Vec<&str> =
                        self.presets.iter().map(|(name, _)| name.as_str()).collect();
                    let list = if defined.is_empty() {
                        "(none)".to_owned()
                    } else {
                        defined.join(", ")
                    };
                    Err(ModelError(format!(
                        "Unknown alias '{reference}'. Defined aliases: {list}"
                    )))
                }
            };
        }
        Ok(ResolvedModel {
            provider: self.default_provider().to_owned(),
            model: reference.to_owned(),
            effort: None,
            reference: reference.to_owned(),
            tier: None,
        })
    }

    /// Provider used for a literal model or a node with no model.
    pub fn default_provider(&self) -> &str {
        self.preset("medium")
            .map_or(CLAUDE_PROVIDER, |p| p.provider.as_str())
    }

    /// The model of a node: its own `model`, else its workflow's; `None` when neither
    /// names one, which leaves the choice to the driver's configured default.
    pub fn resolve_for_node(
        &self,
        node: Option<&ModelRef>,
        workflow: Option<&ModelRef>,
    ) -> Result<Option<ResolvedModel>, ModelError> {
        match node
            .or(workflow)
            .and_then(|reference| self.select(reference))
        {
            Some(reference) => self.resolve(reference).map(Some),
            None if self.default_provider() == CODEX_PROVIDER => self.resolve("medium").map(Some),
            None => Ok(None),
        }
    }
}

fn read_preset(name: &str, entry: &Json) -> Result<ModelPreset, ModelError> {
    match entry {
        Json::String(model) if !model.is_empty() => Ok(ModelPreset::claude(model.clone())),
        Json::Object(_) => {
            let model = entry
                .get("model")
                .and_then(Json::as_str)
                .filter(|model| !model.is_empty());
            let Some(model) = model else {
                return Err(ModelError(format!("'{name}' has no model.")));
            };
            Ok(ModelPreset {
                provider: entry
                    .get("provider")
                    .and_then(Json::as_str)
                    .unwrap_or(CLAUDE_PROVIDER)
                    .to_owned(),
                model: model.to_owned(),
                effort: entry
                    .get("effort")
                    .and_then(Json::as_str)
                    .map(str::to_owned),
            })
        }
        _ => Err(ModelError(format!(
            "'{name}' must be a model id or a {{ provider, model }} preset."
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn factory_profile() -> ModelProfile {
        let config = Json::parse(
            r#"{"aliases":{"@planner":{"provider":"claude","model":"opus"},
                           "@judge":{"provider":"claude","model":"sonnet","effort":"high"}},
                "tiers":{"large":{"provider":"claude","model":"opus"},
                         "medium":{"provider":"claude","model":"sonnet"},
                         "small":"haiku"}}"#,
        )
        .unwrap_or_default();
        ModelProfile::from_run_config(&config).unwrap_or_default()
    }

    fn list(entries: &[&str]) -> ModelRef {
        ModelRef::List(entries.iter().map(|entry| (*entry).to_owned()).collect())
    }

    #[test]
    fn a_list_selects_its_first_defined_alias_else_its_last_entry() {
        let profile = factory_profile();
        assert_eq!(profile.select(&list(&["@judge", "medium"])), Some("@judge"));
        assert_eq!(
            profile.select(&list(&["@nobody", "@planner", "small"])),
            Some("@planner")
        );
        assert_eq!(
            profile.select(&list(&["@nobody", "medium"])),
            Some("medium")
        );
        assert_eq!(
            ModelProfile::new().select(&list(&["@judge", "medium"])),
            Some("medium")
        );
        assert_eq!(
            profile.select(&ModelRef::One("opus".to_owned())),
            Some("opus")
        );
    }

    #[test]
    fn aliases_tiers_and_literals_resolve() {
        let profile = factory_profile();
        let judge = profile
            .resolve("@judge")
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            (judge.model.as_str(), judge.effort.as_deref()),
            ("sonnet", Some("high"))
        );
        let medium = profile
            .resolve("medium")
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            (medium.model.as_str(), medium.tier.as_deref()),
            ("sonnet", Some("medium"))
        );
        let literal = profile
            .resolve("claude-opus-4-7")
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(literal.model, "claude-opus-4-7");
        assert_eq!(literal.tier, None);
    }

    #[test]
    fn an_unknown_alias_fails_with_the_defined_names() {
        let error = factory_profile().resolve("@typo").unwrap_err();
        assert_eq!(
            error.0,
            "Unknown alias '@typo'. Defined aliases: small, medium, large, @planner, @judge"
        );
    }

    #[test]
    fn a_node_model_wins_over_the_workflow_model() {
        let profile = factory_profile();
        let node = list(&["@judge", "medium"]);
        let workflow = ModelRef::One("large".to_owned());
        let resolved = profile
            .resolve_for_node(Some(&node), Some(&workflow))
            .ok()
            .flatten();
        assert_eq!(resolved.map(|model| model.model), Some("sonnet".to_owned()));
        let resolved = profile
            .resolve_for_node(None, Some(&workflow))
            .ok()
            .flatten();
        assert_eq!(resolved.map(|model| model.model), Some("opus".to_owned()));
        assert_eq!(profile.resolve_for_node(None, None), Ok(None));
    }

    #[test]
    fn names_and_providers_are_checked() {
        let mut profile = ModelProfile::new();
        assert!(
            profile
                .set_alias("judge", ModelPreset::claude("sonnet"))
                .is_err()
        );
        assert!(
            profile
                .set_tier("huge", ModelPreset::claude("opus"))
                .is_err()
        );
        let foreign = ModelPreset {
            provider: "unsupported".to_owned(),
            model: "gpt".to_owned(),
            effort: None,
        };
        assert!(profile.set_alias("@x", foreign).is_err());
        assert_eq!(
            ModelRef::from_json(&Json::parse(r#"["@judge","medium"]"#).unwrap_or_default()),
            Some(list(&["@judge", "medium"]))
        );
        assert_eq!(
            ModelRef::from_json(&Json::parse("[]").unwrap_or_default()),
            None
        );
    }
}
