use std::path::Path;

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::json::js_trim;

/// A group of stages the document's front matter declares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Group {
    /// The group's name.
    pub name: String,
    /// One line about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blurb: Option<String>,
    /// The stages it holds, by short name.
    pub stages: Vec<String>,
    /// A slug the console styles the group by.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// The pack's document as read from disk.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PackDocument {
    /// The document's path inside the pack.
    pub path: String,
    /// The document without its front matter.
    pub text: String,
    /// The groups its front matter declares.
    pub groups: Vec<Group>,
    /// The words its front matter gives the console (`round`, `sentBack`).
    pub words: Option<Value>,
    /// The stage its front matter names as the flow's exit.
    pub exit: Option<String>,
    /// Why the document could not be read or its front matter is not valid.
    pub problems: Vec<String>,
    /// Front-matter keys that were ignored.
    pub warnings: Vec<String>,
}

const DEFAULT_DOCUMENT: &str = "how-it-works.md";

fn front_matter(text: &str) -> Option<(String, String)> {
    let normalized = text.replace("\r\n", "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    if js_trim(lines.first()?) != "---" {
        return None;
    }
    let end = lines
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, line)| js_trim(line) == "---")?
        .0;
    let body = lines[end + 1..].join("\n");
    Some((
        lines[1..end].join("\n"),
        body.trim_start_matches(crate::json::is_js_whitespace)
            .to_string(),
    ))
}

fn is_slug(text: &str) -> bool {
    let mut chars = text.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn parse_group(raw: &Value, index: usize) -> Result<Group, String> {
    let map = raw
        .as_object()
        .ok_or_else(|| format!("groups[{index}] must be a mapping"))?;
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .map(js_trim)
        .filter(|n| !n.is_empty());
    let name = name.ok_or_else(|| format!("groups[{index}].name must be a non-empty string"))?;
    let blurb = match map.get("blurb") {
        None | Some(Value::Null) => None,
        Some(Value::String(text))
            if !js_trim(text).is_empty() && js_trim(text).encode_utf16().count() <= 160 =>
        {
            Some(js_trim(text).to_string())
        }
        Some(_) => return Err(format!("groups[{index}].blurb must be 1 to 160 characters")),
    };
    let stages: Option<Vec<String>> = map
        .get("stages")
        .and_then(Value::as_array)
        .filter(|list| !list.is_empty())
        .and_then(|list| {
            list.iter()
                .map(|s| s.as_str().filter(|s| !s.is_empty()).map(str::to_string))
                .collect()
        });
    let stages =
        stages.ok_or_else(|| format!("groups[{index}].stages must list at least one stage"))?;
    let kind = match map.get("kind") {
        None | Some(Value::Null) => None,
        Some(Value::String(kind)) if is_slug(kind) => Some(kind.clone()),
        Some(_) => return Err(format!("groups[{index}].kind: a kind is a lowercase slug")),
    };
    Ok(Group {
        name: name.to_string(),
        blurb,
        stages,
        kind,
    })
}

/// What a document's front matter declares.
struct FrontMatter {
    groups: Vec<Group>,
    words: Option<Value>,
    exit: Option<String>,
    warnings: Vec<String>,
}

fn parse_front_matter(yaml: &str) -> Result<FrontMatter, String> {
    let raw = crate::yaml::parse(yaml)
        .map_err(|error| format!("its frontmatter is not valid YAML: {error}"))?;
    let empty = Map::new();
    let map = match &raw {
        Value::Null => &empty,
        Value::Object(map) => map,
        _ => return Err("its frontmatter is invalid: must be a mapping".to_string()),
    };
    let invalid = |detail: String| format!("its frontmatter is invalid: {detail}");
    let mut groups = Vec::new();
    match map.get("groups") {
        None | Some(Value::Null) => {}
        Some(Value::Array(list)) => {
            for (index, group) in list.iter().enumerate() {
                groups.push(parse_group(group, index).map_err(invalid)?);
            }
        }
        Some(_) => return Err(invalid("groups must be a list".to_string())),
    }
    let words = match map.get("words") {
        None | Some(Value::Null) => None,
        Some(Value::Object(words)) => {
            let mut trimmed = Map::new();
            for (name, word) in words {
                let mut chars = name.chars();
                let named = matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
                    && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
                let word = word
                    .as_str()
                    .map(js_trim)
                    .filter(|w| !w.is_empty() && w.encode_utf16().count() <= 80);
                match (named, word) {
                    (true, Some(word)) => trimmed.insert(name.clone(), json!(word)),
                    _ => {
                        return Err(invalid(format!(
                            "words.{name} must be a word name with 1 to 80 characters"
                        )));
                    }
                };
            }
            Some(Value::Object(trimmed))
        }
        Some(_) => return Err(invalid("words must be a mapping".to_string())),
    };
    let exit = match map.get("exit") {
        None | Some(Value::Null) => None,
        Some(Value::String(exit)) if !exit.is_empty() => Some(exit.clone()),
        Some(_) => return Err(invalid("exit must be a non-empty string".to_string())),
    };
    let mut warnings: Vec<String> = map
        .keys()
        .filter(|key| !["groups", "words", "exit"].contains(&key.as_str()))
        .map(|key| format!("unknown front-matter key '{key}' is ignored"))
        .collect();
    for (index, group) in map
        .get("groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .enumerate()
    {
        for key in group.as_object().into_iter().flat_map(Map::keys) {
            if !["name", "blurb", "stages", "kind"].contains(&key.as_str()) {
                warnings.push(format!(
                    "unknown front-matter key 'groups[{index}].{key}' is ignored"
                ));
            }
        }
    }
    Ok(FrontMatter {
        groups,
        words,
        exit,
        warnings,
    })
}

/// Reads the document the manifest names, or `how-it-works.md` when it names none and the file
/// exists (`loadPackDocument`).
pub(crate) fn load_document(pack_dir: &Path, named: Option<&str>) -> Option<PackDocument> {
    let path = named.unwrap_or(DEFAULT_DOCUMENT);
    let place = if named.is_some() {
        path.to_string()
    } else {
        format!("{path} (read because the manifest names no document)")
    };
    let unread = |problems: Vec<String>, text: String| PackDocument {
        path: path.to_string(),
        text,
        groups: Vec::new(),
        words: None,
        exit: None,
        problems,
        warnings: Vec::new(),
    };
    let text = match std::fs::read_to_string(pack_dir.join(path)) {
        Ok(text) => text,
        Err(error) if named.is_none() && error.kind() == std::io::ErrorKind::NotFound => {
            return None;
        }
        Err(error) => {
            return Some(unread(
                vec![format!("{place} could not be read: {error}")],
                String::new(),
            ));
        }
    };
    let Some((yaml, body)) = front_matter(&text) else {
        return Some(unread(Vec::new(), text));
    };
    Some(match parse_front_matter(&yaml) {
        Err(problem) => unread(vec![format!("{place}: {problem}")], body),
        Ok(FrontMatter {
            groups,
            words,
            exit,
            warnings,
        }) => PackDocument {
            path: path.to_string(),
            text: body,
            groups,
            words,
            exit,
            problems: Vec::new(),
            warnings: warnings
                .into_iter()
                .map(|warning| format!("{place}: {warning}"))
                .collect(),
        },
    })
}

/// The groups that hold at least one stage of the flow, each stage in one group only, and what
/// was dropped on the way (`checkGroups`).
pub(crate) fn check_groups(groups: &[Group], stages: &[String]) -> (Vec<Group>, Vec<String>) {
    let mut seen: Vec<&str> = Vec::new();
    let mut problems = Vec::new();
    let mut kept = Vec::new();
    for group in groups {
        let mut held = Vec::new();
        for stage in &group.stages {
            if !stages.contains(stage) {
                problems.push(format!(
                    "group '{}' names '{stage}', which is not a stage of the pack's flow",
                    group.name
                ));
            } else if seen.contains(&stage.as_str()) {
                problems.push(format!("stage '{stage}' is in more than one group"));
            } else {
                seen.push(stage);
                held.push(stage.clone());
            }
        }
        if !held.is_empty() {
            kept.push(Group {
                stages: held,
                ..group.clone()
            });
        }
    }
    (kept, problems)
}

/// The stages of the flow no group holds, when the document has groups (`ungroupedStages`).
pub(crate) fn ungrouped(groups: &[Group], in_flow: &[String]) -> Vec<String> {
    if groups.is_empty() {
        return Vec::new();
    }
    in_flow
        .iter()
        .filter(|stage| !groups.iter().any(|group| group.stages.contains(stage)))
        .map(|stage| format!("stage '{stage}' is in no group"))
        .collect()
}

/// The pack's `.shared/metric-views.json` as the console receives it: `names`, `cards` and a
/// `problem` when the file is not usable; `None` when the pack has no such file.
pub(crate) fn load_metric_views(pack_dir: &Path) -> Option<Value> {
    let path = ".shared/metric-views.json";
    let content = match std::fs::read_to_string(pack_dir.join(path)) {
        Ok(content) => content,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return None;
        }
        Err(error) => {
            return Some(json!({ "names": {}, "cards": [], "problem": error.to_string() }));
        }
    };
    let problem = |text: String| Some(json!({ "names": {}, "cards": [], "problem": text }));
    let parsed: Value = match serde_json::from_str(&content) {
        Ok(parsed) => parsed,
        Err(error) => return problem(format!("{path} is not JSON: {error}")),
    };
    let Some(map) = parsed.as_object() else {
        return problem(format!("{path} is invalid: : must be an object"));
    };
    let cards = match map.get("cards").and_then(Value::as_array) {
        Some(cards)
            if !cards.is_empty() && cards.len() <= 6 && cards.iter().all(Value::is_object) =>
        {
            cards.clone()
        }
        _ => return problem(format!("{path} is invalid: cards: must list 1 to 6 cards")),
    };
    let names = match map.get("names") {
        None => json!({}),
        Some(names) if names.is_object() => names.clone(),
        Some(_) => return problem(format!("{path} is invalid: names: must be an object")),
    };
    if let Some(key) = map
        .keys()
        .find(|key| !["names", "cards"].contains(&key.as_str()))
    {
        return problem(format!("{path} is invalid: : Unrecognized key: \"{key}\""));
    }
    Some(json!({ "names": names, "cards": cards, "problem": null }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn front_matter_is_split_from_the_body() {
        let (yaml, body) =
            front_matter("---\nexit: land\n---\n\n# Title\ntext\n").unwrap_or_default();
        assert_eq!(yaml, "exit: land");
        assert_eq!(body, "# Title\ntext\n");
        assert_eq!(front_matter("# No front matter\n"), None);
    }

    #[test]
    fn groups_keep_only_flow_stages_once() {
        let groups = vec![
            Group {
                name: "A".to_string(),
                blurb: None,
                stages: vec!["plan".to_string(), "ghost".to_string()],
                kind: None,
            },
            Group {
                name: "B".to_string(),
                blurb: None,
                stages: vec!["plan".to_string()],
                kind: None,
            },
        ];
        let (kept, problems) = check_groups(&groups, &["plan".to_string(), "land".to_string()]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].stages, ["plan"]);
        assert_eq!(
            problems,
            [
                "group 'A' names 'ghost', which is not a stage of the pack's flow",
                "stage 'plan' is in more than one group"
            ]
        );
        assert_eq!(
            ungrouped(&kept, &["plan".to_string(), "land".to_string()]),
            ["stage 'land' is in no group"]
        );
    }
}
