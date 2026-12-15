use crate::request::OPERATIONS;

/// The shape of one request value, as much of JSON Schema as the help needs.
enum Shape {
    Text,
    Integer,
    Boolean,
    Null,
    Never,
    /// A string the caller cannot choose.
    Const(&'static str),
    /// The literal `true`.
    True,
    Choice(&'static [&'static str]),
    Object(Vec<Field>),
    List(Box<Shape>),
    AnyOf(Vec<Shape>),
}

struct Field {
    name: &'static str,
    required: bool,
    shape: Shape,
    note: Option<&'static str>,
}

fn required(name: &'static str, shape: Shape) -> Field {
    Field {
        name,
        required: true,
        shape,
        note: None,
    }
}

fn optional(name: &'static str, shape: Shape) -> Field {
    Field {
        name,
        required: false,
        shape,
        note: None,
    }
}

fn repo() -> Shape {
    Shape::Object(vec![
        required("host", Shape::Text),
        required("path", Shape::Text),
    ])
}

fn item() -> Shape {
    Shape::Object(vec![
        required("repo", repo()),
        required("number", Shape::Integer),
    ])
}

fn subject() -> Shape {
    Shape::Object(vec![
        required("kind", Shape::Choice(&["issue", "pr"])),
        required("ref", item()),
    ])
}

fn by_ref() -> Shape {
    Shape::Object(vec![required("ref", item())])
}

fn labelled() -> Shape {
    Shape::Object(vec![
        required("subject", subject()),
        required("name", Shape::Text),
    ])
}

const MARKER_NOTE: &str = "Chosen for this one item and used by no other; a create that repeats a marker returns the item it first created. The body's first line must be this marker.";

/// The request one subcommand reads, or `None` for a name this engine does not serve.
fn request_shape(subcommand: &str) -> Option<Shape> {
    use Shape::{AnyOf, Boolean, Choice, Const, Integer, List, Never, Null, Object, Text, True};
    Some(match subcommand {
        "resolve" => Object(vec![
            required("remote", AnyOf(vec![Text, Null])),
            optional("web", True),
        ]),
        "checks" | "checks.state" => {
            Object(vec![required("ref", item()), optional("revision", Text)])
        }
        "checks.commit" => Object(vec![
            required("repo", repo()),
            required(
                "at",
                AnyOf(vec![
                    Object(vec![
                        required("kind", Const("revision")),
                        required("revision", Text),
                    ]),
                    Object(vec![required("kind", Const("default_branch"))]),
                ]),
            ),
        ]),
        "checks.logs" => Object(vec![
            required("repo", repo()),
            required(
                "unit",
                Object(vec![
                    required("kind", Choice(&["check", "commit_status"])),
                    required("id", Text),
                    required("name", Text),
                ]),
            ),
            optional("maxBytes", Integer),
        ]),
        "workitem.view" | "pr.reviews" | "pr.threads" | "pr.merge-state" | "pr.files"
        | "pr.ready" | "pr.close" => by_ref(),
        "workitem.create" => Object(vec![
            required("repo", repo()),
            required("title", Text),
            required("body", Text),
            Field {
                name: "marker",
                required: true,
                shape: Text,
                note: Some(MARKER_NOTE),
            },
        ]),
        "workitem.label.add" | "workitem.label.remove" | "workitem.label.added" => labelled(),
        "workitem.assignee.add" => Object(vec![required("ref", item()), required("login", Text)]),
        "actor.self" => Object(vec![required("repo", repo())]),
        "repo.overview" => Object(vec![
            required("repo", repo()),
            required("since", Text),
            optional("limit", Integer),
        ]),
        "workitem.list" => Object(vec![required("repo", repo()), required("label", Text)]),
        "workitem.search" => Object(vec![
            required("repo", repo()),
            required("text", Text),
            optional("kind", Choice(&["issue", "pr"])),
            optional("state", Choice(&["open", "closed", "any"])),
            optional("limit", Integer),
        ]),
        "workitem.comment.upsert" => Object(vec![
            required("subject", subject()),
            required("marker", Text),
            required("body", Text),
        ]),
        "workitem.close" => Object(vec![
            required("ref", item()),
            required("reason", Choice(&["completed", "not_planned", "duplicate"])),
        ]),
        "workitem.comments" => Object(vec![required("subject", subject())]),
        "pr.view" => Object(vec![required(
            "selector",
            AnyOf(vec![
                Object(vec![
                    required("kind", Const("number")),
                    required("ref", item()),
                ]),
                Object(vec![
                    required("kind", Const("head")),
                    required("repo", repo()),
                    required("headRepo", repo()),
                    required("head", Text),
                    optional("base", Text),
                    optional("state", Choice(&["open", "any"])),
                ]),
            ]),
        )]),
        "pr.create" => Object(vec![
            required("repo", repo()),
            required("headRepo", repo()),
            required("head", Text),
            required("headRevision", Text),
            required("base", Text),
            required("title", Text),
            required("body", Text),
            required("draft", Boolean),
        ]),
        "pr.merge" => Object(vec![
            required("ref", item()),
            required("method", Choice(&["merge", "squash"])),
            required(
                "conditions",
                Object(vec![
                    required("head", Text),
                    optional("base", Text),
                    optional("tree", Text),
                ]),
            ),
        ]),
        "pr.review.submit" => Object(vec![
            required("ref", item()),
            required("commit", Text),
            required("key", Text),
            required("summary", Text),
            required(
                "comments",
                List(Box::new(Object(vec![
                    required("path", Text),
                    required("line", Integer),
                    required("body", Text),
                ]))),
            ),
        ]),
        "attachment.put" => Object(vec![
            required("repo", repo()),
            required(
                "contentType",
                Choice(&["image/png", "image/jpeg", "image/gif", "image/webp"]),
            ),
            required("content", Text),
        ]),
        "check" => {
            let operations = || required("operations", List(Box::new(Text)));
            AnyOf(vec![
                Object(vec![
                    operations(),
                    required("host", Text),
                    optional("remote", Never),
                    optional("repo", Never),
                ]),
                Object(vec![
                    operations(),
                    required("remote", Text),
                    optional("host", Never),
                    optional("repo", Never),
                ]),
                Object(vec![
                    operations(),
                    required("repo", repo()),
                    optional("host", Never),
                    optional("remote", Never),
                ]),
            ])
        }
        _ => return None,
    })
}

fn indent(text: &str) -> String {
    text.split('\n')
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("  {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn union(members: Vec<String>) -> String {
    let mut unique: Vec<String> = Vec::new();
    for member in members {
        if !unique.contains(&member) {
            unique.push(member);
        }
    }
    if unique.is_empty() {
        "never".to_owned()
    } else {
        unique.join(" | ")
    }
}

/// The TypeScript type of the values a shape admits.
fn type_of(shape: &Shape) -> String {
    match shape {
        Shape::Text => "string".to_owned(),
        Shape::Integer => "number".to_owned(),
        Shape::Boolean => "boolean".to_owned(),
        Shape::Null => "null".to_owned(),
        Shape::Never => "never".to_owned(),
        Shape::Const(value) => format!("'{value}'"),
        Shape::True => "true".to_owned(),
        Shape::Choice(options) => {
            union(options.iter().map(|option| format!("'{option}'")).collect())
        }
        Shape::Object(fields) => {
            let members: Vec<String> = fields
                .iter()
                .map(|field| {
                    let mark = if field.required { "" } else { "?" };
                    format!("readonly {}{mark}: {};", field.name, type_of(&field.shape))
                })
                .collect();
            format!("{{\n{}\n}}", indent(&members.join("\n")))
        }
        Shape::List(items) => format!("ReadonlyArray<{}>", type_of(items)),
        Shape::AnyOf(alternatives) => union(alternatives.iter().map(type_of).collect()),
    }
}

/// The template of the smallest request a shape admits: only required properties and the
/// first alternative. Every value the caller supplies is a bare token outside JSON quotes,
/// so a template with a value left unfilled is not JSON and is refused before dispatch.
fn template(shape: &Shape, name: &str) -> String {
    match shape {
        Shape::Text => format!("<{name}>"),
        Shape::Integer => format!("<{name}: integer>"),
        Shape::Boolean => format!("<{name}: boolean>"),
        Shape::Null => format!("<{name}: null>"),
        // No request requires a value that admits nothing.
        Shape::Never => format!("<{name}: never>"),
        Shape::Const(value) => format!("\"{value}\""),
        Shape::True => "true".to_owned(),
        Shape::Choice(options) => format!("<{name}: {}>", options.join("|")),
        Shape::Object(fields) => {
            let filled: Vec<String> = fields
                .iter()
                .filter(|field| field.required)
                .map(|field| format!("\"{}\":{}", field.name, template(&field.shape, field.name)))
                .collect();
            format!("{{{}}}", filled.join(","))
        }
        Shape::List(items) => format!("[{}]", template(items, name)),
        Shape::AnyOf(alternatives) => alternatives
            .first()
            .map(|first| template(first, name))
            .unwrap_or_default(),
    }
}

/// Every described property as `dotted.path: description`, from all alternatives, once each.
fn notes(shape: &Shape, path: &str, found: &mut Vec<(String, &'static str)>) {
    match shape {
        Shape::Object(fields) => {
            for field in fields {
                let at = if path.is_empty() {
                    field.name.to_owned()
                } else {
                    format!("{path}.{}", field.name)
                };
                if let Some(note) = field.note
                    && !found.iter().any(|(known, _)| *known == at)
                {
                    found.push((at.clone(), note));
                }
                notes(&field.shape, &at, found);
            }
        }
        Shape::List(items) => notes(items, path, found),
        Shape::AnyOf(alternatives) => {
            for alternative in alternatives {
                notes(alternative, path, found);
            }
        }
        _ => {}
    }
}

/// What one subcommand does, in the original words.
fn description(subcommand: &str) -> Option<&'static str> {
    Some(match subcommand {
        "resolve" => "Resolve an explicit remote through optional forge plugins",
        "checks" | "checks.state" => "Observe checks for an explicit qualified pull request",
        "check" => {
            "Check before a run spends that a plugin serves a host, supports the named\noperations and has a credential; for a remote or repo whose plugin serves\npr.view, one pr.view by head proves the forge accepts the credential, so it\nneeds pull-request read on the repository. Exits 1 with the reason"
        }
        "checks.commit" => "Observe checks on a commit or on the default branch head",
        "checks.logs" => "Read the end of one check unit's log",
        "workitem.view" => "Read a qualified work item",
        "workitem.create" => "Create an issue or recover its canonical marker",
        "workitem.label.add" => "Add one label to an issue or pull request, keeping the rest",
        "workitem.label.remove" => {
            "Remove one label from an issue or pull request, keeping the rest"
        }
        "workitem.assignee.add" => "Assign one user to an issue, keeping its other assignees",
        "actor.self" => "Read the forge account the plugin acts as for a repository",
        "repo.overview" => {
            "Read a repository at a glance: facts, issue and pull request counts with list URLs, and the newest open ones"
        }
        "workitem.list" => "List open issues and pull requests that carry one label",
        "workitem.label.added" => "Read when a label was last added to an issue or pull request",
        "workitem.search" => "Search issues and pull requests in a repository by text",
        "workitem.comment.upsert" => "Write the one marked comment on an issue or pull request",
        "workitem.close" => "Close an issue with a reason and verify the result",
        "workitem.comments" => "Read every comment on an issue or pull request with its author",
        "pr.view" => "Read a pull request by number or by qualified head",
        "pr.create" => "Open a pull request and verify it by reading it back",
        "pr.ready" => "Take a pull request out of draft and verify the result",
        "pr.close" => "Close a pull request without merging and verify the result",
        "pr.merge" => "Merge a pull request pinned to its approved head",
        "pr.reviews" => "Read submitted reviews and root review comments",
        "pr.threads" => "Read every review thread with its comments, creation times and resolution",
        "pr.merge-state" => {
            "Read how far a pull request is behind its base branch and whether it merges into it"
        }
        "pr.files" => "Read every file a pull request changes, with its patch",
        "pr.review.submit" => {
            "Submit a comment review with inline findings at one commit (presentation, not a gate)"
        }
        "attachment.put" => {
            "Store an image in the repository and return a link a comment can embed"
        }
        _ => return None,
    })
}

/// The column descriptions align to, and the spec length past which one wraps below.
const DESC_COLUMN: usize = 29;
const SPEC_WRAP_THRESHOLD: usize = 35;

fn spec_line(spec: &str, description: &str) -> String {
    let mut parts = description.split('\n');
    let first = parts.next().unwrap_or("");
    let length = spec.chars().count();
    let mut lines = vec![if length > SPEC_WRAP_THRESHOLD {
        // The spec overflows the column: the description goes on its own line.
        format!("  {spec}\n{}{first}", " ".repeat(DESC_COLUMN))
    } else if length + 2 <= DESC_COLUMN {
        let pad = " ".repeat((DESC_COLUMN - length - 2).max(1));
        format!("  {spec}{pad}{first}")
    } else {
        format!("  {spec} {first}")
    }];
    lines.extend(parts.map(|part| format!("{}{part}", " ".repeat(DESC_COLUMN))));
    lines.join("\n")
}

/// The subcommands the group's help lists, in the original order: the two the global index
/// names, the check, then every other operation.
fn listed() -> Vec<&'static str> {
    let mut subcommands = vec!["resolve", "checks", "check"];
    subcommands.extend(OPERATIONS.iter().copied().filter(|op| *op != "resolve"));
    subcommands
}

/// The help of `forge` (every operation) or of one subcommand (its request and an example),
/// as `program forge [subcommand] --help` prints it. `program` is the name the caller ran:
/// `foundry` under the alias a step sees, `foundry` otherwise. A subcommand this engine does
/// not serve gets the same frame with no command in it, as Legacy answers an unknown one.
pub fn forge_help(program: &str, subcommand: Option<&str>) -> String {
    let entries: Vec<&str> = match subcommand {
        None => listed(),
        Some(name) => listed()
            .into_iter()
            .filter(|listed| *listed == name)
            .collect(),
    };
    let title = if program == "foundry" {
        "Foundry CLI - Run local workflows".to_owned()
    } else {
        format!("{program} forge - GitHub operations for the steps of a run")
    };
    let mut sections = vec![
        title,
        String::new(),
        "Usage:".to_owned(),
        format!("  {program} <command> [subcommand] [options] [arguments]"),
        String::new(),
        "Commands:".to_owned(),
        entries
            .iter()
            .map(|entry| spec_line(&format!("forge {entry}"), description(entry).unwrap_or("")))
            .collect::<Vec<_>>()
            .join("\n"),
    ];
    if !entries.is_empty() {
        sections.push(String::new());
        sections.push("Options:".to_owned());
        sections.push(
            [
                spec_line(
                    "--data <json>",
                    "Structured request without operationId or op",
                ),
                spec_line(
                    "--data-file <path>",
                    "Read that request from a file, keeping authored content out of argv",
                ),
            ]
            .join("\n"),
        );
    }
    // One entry's own help also states the request it reads; the group's help lists many.
    let request = match entries.as_slice() {
        [only] => request_shape(only).map(|shape| (*only, shape)),
        _ => None,
    };
    let mut examples = Vec::new();
    if let Some((name, shape)) = &request {
        sections.push(String::new());
        sections.push("Request (--data):".to_owned());
        sections.push(indent(&type_of(shape)));
        let mut found = Vec::new();
        notes(shape, "", &mut found);
        if !found.is_empty() {
            sections.push(String::new());
            sections.push(
                found
                    .iter()
                    .map(|(path, note)| format!("  {path}: {note}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        examples.push(format!(
            "{program} forge {name} --data '{}'",
            template(shape, "value")
        ));
    }
    if !entries.is_empty() {
        examples.push(format!(
            "{program} forge <operation> --help    # that operation's request fields and an example"
        ));
    }
    if !examples.is_empty() {
        sections.push(String::new());
        sections.push("Examples:".to_owned());
        sections.push(
            examples
                .iter()
                .map(|text| format!("  {text}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    format!("\n{}\n", sections.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_served_operation_has_a_description_and_a_request() {
        for op in OPERATIONS.iter().copied().chain(["check", "checks"]) {
            assert!(description(op).is_some(), "{op} has no description");
            assert!(request_shape(op).is_some(), "{op} has no request shape");
        }
    }

    #[test]
    fn one_operations_help_states_its_request_and_a_template() {
        let help = forge_help("foundry", Some("checks.state"));
        let expected = "
Foundry CLI - Run local workflows

Usage:
  foundry <command> [subcommand] [options] [arguments]

Commands:
  forge checks.state         Observe checks for an explicit qualified pull request

Options:
  --data <json>              Structured request without operationId or op
  --data-file <path>         Read that request from a file, keeping authored content out of argv

Request (--data):
  {
    readonly ref: {
      readonly repo: {
        readonly host: string;
        readonly path: string;
      };
      readonly number: number;
    };
    readonly revision?: string;
  }

Examples:
  foundry forge checks.state --data '{\"ref\":{\"repo\":{\"host\":<host>,\"path\":<path>},\"number\":<number: integer>}}'
  foundry forge <operation> --help    # that operation's request fields and an example
";
        assert_eq!(help, expected);
    }

    #[test]
    fn templates_take_the_first_alternative_and_only_required_fields() {
        let shape = |name: &str| request_shape(name).map(|shape| template(&shape, "value"));
        assert_eq!(shape("resolve").as_deref(), Some("{\"remote\":<remote>}"));
        assert_eq!(
            shape("pr.view").as_deref(),
            Some(
                "{\"selector\":{\"kind\":\"number\",\"ref\":{\"repo\":{\"host\":<host>,\"path\":<path>},\"number\":<number: integer>}}}"
            )
        );
        assert_eq!(
            shape("check").as_deref(),
            Some("{\"operations\":[<operations>],\"host\":<host>}")
        );
        assert_eq!(
            shape("workitem.close").as_deref(),
            Some(
                "{\"ref\":{\"repo\":{\"host\":<host>,\"path\":<path>},\"number\":<number: integer>},\"reason\":<reason: completed|not_planned|duplicate>}"
            )
        );
    }

    #[test]
    fn the_group_help_lists_every_served_operation_and_wraps_long_specs() {
        let help = forge_help("foundry", None);
        for op in OPERATIONS {
            if op != "checks.state" {
                assert!(
                    help.contains(&format!("  forge {op}")),
                    "{op} is not listed"
                );
            }
        }
        assert!(help.contains("  forge resolve              Resolve an explicit remote"));
        // A spec of 28 to 35 characters keeps one space; a longer one wraps.
        assert!(help.contains("  forge workitem.comment.upsert Write the one marked comment"));
        assert!(help.contains(&format!(
            "  forge check                Check before a run spends that a plugin serves a host, supports the named\n{}operations and has a credential",
            " ".repeat(29)
        )));
        assert!(!help.contains("Request (--data):"));
        assert!(help.contains("  foundry forge <operation> --help"));
        // A description is one note per described field.
        let create = forge_help("foundry", Some("workitem.create"));
        assert!(create.contains("\n  marker: Chosen for this one item and used by no other;"));
    }

    #[test]
    fn an_unknown_subcommand_gets_an_empty_frame() {
        let help = forge_help("foundry", Some("pr.teleport"));
        assert!(help.ends_with("Commands:\n\n"));
    }
}
