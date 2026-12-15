use serde_json::{Map, Value, json};

use crate::model::AskOption;

const OPTION_ID_PATTERN: &str = "^[a-z0-9]+(-[a-z0-9]+)*$";

const ASKS_DESCRIPTION: &str = "Decisions you leave for an operator. Leave one when finishing your work needs a decision that is not yours to make: the work can be read two ways that lead to different changes; doing it means giving up something the project holds to; or the right answer depends on where the project is going or what it costs someone else. Do not leave one for a choice you can make yourself (make it and say why), for something the project already decided, for something you can find out by reading or running, for a doubt rather than a decision, or to ask permission to do your work. If nobody would choose differently from you, it is not an ask. Leave every decision you need, not only the first. What happens after: when this run completes, each ask opens for an operator on the item the run is for. The operator answers it (choosing an option, accepting the recommendation, or saying what to do instead) or withdraws it. When every ask is answered or withdrawn, the set is settled and the engine records it on the item. A later completed run of this workflow on the same item replaces the asks still open. Work that depends on an open ask should wait for its answer, not build on your recommendation. Leave the list empty when there is nothing to decide.";

/// The JSON Schema of the asks a run leaves.
///
/// Without declared options every ask writes its own two to four options. With the options a
/// workflow declares under `returns.options`, an ask writes none and recommends one by id.
pub fn asks_schema(options: Option<&[AskOption]>) -> Value {
    let recommended = match options {
        None => json!({
            "type": "string",
            "pattern": OPTION_ID_PATTERN,
            "description": "The id of the option you would take."
        }),
        Some(options) => {
            let offered: Vec<String> = options
                .iter()
                .map(|option| format!("'{}': {} (cost: {})", option.id, option.does, option.cost))
                .collect();
            json!({
                "type": "string",
                "enum": options.iter().map(|option| option.id.clone()).collect::<Vec<_>>(),
                "description": format!("The id of the option you would take. Every ask offers: {}.", offered.join("; "))
            })
        }
    };
    let mut properties = Map::new();
    properties.insert(
        "question".to_string(),
        json!({
            "type": "string",
            "minLength": 1,
            "description": "One sentence that can be answered by picking an option. Name the thing: the file, the command, the behaviour."
        }),
    );
    properties.insert(
        "context".to_string(),
        json!({
            "type": "string",
            "minLength": 1,
            "description": "What is at stake and why it came up, in a few sentences: what you found, not how you found it. The operator reads it later, without your run open."
        }),
    );
    if options.is_none() {
        properties.insert(
            "options".to_string(),
            json!({
                "minItems": 2,
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "id": {
                            "type": "string",
                            "pattern": OPTION_ID_PATTERN,
                            "description": "The option's id: kebab-case, one token (e.g. 'keep-the-flag'). The answer names it."
                        },
                        "does": {
                            "type": "string",
                            "minLength": 1,
                            "description": "What choosing this option does: the change or action that follows from it."
                        },
                        "cost": {
                            "type": "string",
                            "minLength": 1,
                            "description": "What this option costs: what is given up, what breaks, what has to follow."
                        }
                    },
                    "required": ["id", "does", "cost"],
                    "additionalProperties": false,
                    "description": "One real choice. An option nobody would pick is not an option."
                },
                "description": "Two to four real choices. The id 'other' is reserved: every ask also offers it, answered with text."
            }),
        );
    }
    properties.insert(
        "recommendation".to_string(),
        json!({
            "anyOf": [
                {
                    "type": "object",
                    "properties": {
                        "option": { "anyOf": [recommended, { "type": "null" }] },
                        "why": {
                            "type": "string",
                            "minLength": 1,
                            "description": "Why that option, in a sentence or two. If you are not sure, say what would change your mind. With option null: why you recommend none, such as what only the operator can weigh."
                        }
                    },
                    "required": ["option", "why"],
                    "additionalProperties": false
                },
                { "type": "null" }
            ],
            "description": "The option you recommend and why. When you have no basis to choose between the options, set option to null and say why: the operator then sees that the ask has no recommendation, and your reason. Do not name an option you would not choose."
        }),
    );
    properties.insert(
        "artifacts".to_string(),
        json!({
            "type": "array",
            "items": {
                "type": "object",
                "properties": {
                    "type": { "type": "string", "const": "foundry_artifact", "description": "Always \"foundry_artifact\"." },
                    "run_id": {
                        "type": "string",
                        "minLength": 1,
                        "description": "The id of this run ($WORKFLOW_ID); a pointer names its own run only."
                    },
                    "path": {
                        "type": "string",
                        "minLength": 1,
                        "description": "The file's path relative to this run's artifacts directory ($ARTIFACTS_DIR)."
                    }
                },
                "required": ["type", "run_id", "path"],
                "description": "A file this run wrote under its artifacts directory."
            },
            "description": "Artifacts of this run the operator should read to decide, as artifact pointers; empty when there are none."
        }),
    );
    let mut item = Map::new();
    item.insert("type".to_string(), json!("object"));
    item.insert("properties".to_string(), Value::Object(properties));
    match options {
        None => {
            item.insert(
                "required".to_string(),
                json!([
                    "question",
                    "context",
                    "options",
                    "recommendation",
                    "artifacts"
                ]),
            );
            item.insert("additionalProperties".to_string(), json!(false));
        }
        Some(options) => {
            item.insert(
                "required".to_string(),
                json!(["question", "context", "recommendation", "artifacts"]),
            );
            item.insert("additionalProperties".to_string(), json!(false));
            let ids: Vec<String> = options
                .iter()
                .map(|option| format!("'{}'", option.id))
                .collect();
            item.insert(
                "description".to_string(),
                json!(format!(
                    "An ask of a workflow whose returns.options supplies its options, so write no options: every ask offers {}. Recommend one by its id, or recommend none with option null and say why.",
                    ids.join(", ")
                )),
            );
        }
    }
    json!({ "type": "array", "items": Value::Object(item), "description": ASKS_DESCRIPTION })
}

/// Adds the asks schema to a returns node's output schema under `field`, unless the schema
/// already declares that property (`withEngineResultSchemas`).
pub(crate) fn add_asks_schema(
    output_format: &mut Value,
    field: &str,
    options: Option<&[AskOption]>,
) {
    let Some(schema) = output_format.as_object_mut() else {
        return;
    };
    let mut properties = match schema.get("properties") {
        Some(Value::Object(properties)) => properties.clone(),
        _ => Map::new(),
    };
    if properties.contains_key(field) {
        return;
    }
    let mut required = match schema.get("required") {
        Some(Value::Array(required)) => required.clone(),
        _ => Vec::new(),
    };
    properties.insert(field.to_string(), asks_schema(options));
    if !required.iter().any(|name| name.as_str() == Some(field)) {
        required.push(Value::String(field.to_string()));
    }
    schema.insert("properties".to_string(), Value::Object(properties));
    schema.insert("required".to_string(), Value::Array(required));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declared_options_replace_the_options_property() {
        let options = [
            AskOption {
                id: "keep".to_string(),
                label: None,
                does: "Keeps it.".to_string(),
                cost: "Nothing.".to_string(),
            },
            AskOption {
                id: "drop".to_string(),
                label: None,
                does: "Drops it.".to_string(),
                cost: "The work.".to_string(),
            },
        ];
        let open = asks_schema(None);
        let declared = asks_schema(Some(&options));
        assert!(open["items"]["properties"]["options"].is_object());
        assert!(declared["items"]["properties"].get("options").is_none());
        let option = &declared["items"]["properties"]["recommendation"]["anyOf"][0]["properties"]["option"]
            ["anyOf"][0];
        assert_eq!(option["enum"], json!(["keep", "drop"]));
        assert_eq!(
            option["description"],
            json!(
                "The id of the option you would take. Every ask offers: 'keep': Keeps it. (cost: Nothing.); 'drop': Drops it. (cost: The work.)."
            )
        );
        assert_eq!(
            declared["items"]["required"],
            json!(["question", "context", "recommendation", "artifacts"])
        );
    }

    #[test]
    fn the_schema_is_appended_once_and_required() {
        let mut schema = json!({ "type": "object", "properties": { "outcome": { "type": "string" } }, "required": ["outcome"] });
        add_asks_schema(&mut schema, "asks", None);
        let keys: Vec<&String> = schema["properties"]
            .as_object()
            .map(|p| p.keys().collect())
            .unwrap_or_default();
        assert_eq!(keys, ["outcome", "asks"]);
        assert_eq!(schema["required"], json!(["outcome", "asks"]));
        let before = schema.clone();
        add_asks_schema(&mut schema, "asks", None);
        assert_eq!(schema, before);
    }
}
