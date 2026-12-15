use std::path::{Path, PathBuf};
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use crate::exec::{
    ExecCommand, ExecKind, ExecOptions, ExecRun, failed_report, input_env_vars, prepare_scratch,
};
use crate::failure::{FailureClass, NodeFailure, NodeFailureKind};
use crate::files;
use crate::node::{NodeObserver, NodeRef, NodeReport, RunContext};
use crate::runner::Runner;
use crate::step_env::StepEnv;
use crate::template::{Binding, Surface, substitute};
use crate::value::json_quote;

/// The source of the `foundry:script` module, provided by this crate.
const MODULE_SOURCE: &str = include_str!("../assets/foundry-script.ts");

/// How many folders deep a script may sit under a script directory
/// (`MAX_SCRIPT_DISCOVERY_DEPTH`): one level of grouping, no nesting.
const MAX_SCRIPT_DISCOVERY_DEPTH: usize = 1;

/// A `script:` node with `runtime: bun`.
#[derive(Debug, Clone, PartialEq)]
pub struct ScriptSpec {
    /// The node.
    pub node: NodeRef,
    /// The `script:` field: inline code, or the name of a script file.
    pub script: String,
    /// The node's own `with:` bindings, in the order written. Each reaches the script as
    /// `INPUTS_<NAME>`, which `input('<name>')` reads.
    pub with: Vec<(String, Binding)>,
    /// Where a named script is looked up, nearest first: the `scripts/` directory of the
    /// workflow the node was written in, then the pack's `.shared/scripts/`.
    pub script_dirs: Vec<PathBuf>,
    /// What the node declares besides its script.
    pub options: ExecOptions,
}

impl ScriptSpec {
    /// A node that runs `script` and declares nothing else.
    pub fn new(node: NodeRef, script: impl Into<String>) -> Self {
        Self {
            node,
            script: script.into(),
            with: Vec::new(),
            script_dirs: Vec::new(),
            options: ExecOptions::default(),
        }
    }
}

/// True when a `script:` value is code rather than the name of a script file: it holds a
/// line break, a space, or a character no file name of a script has (`isInlineScript`).
pub fn is_inline_script(script: &str) -> bool {
    script.contains('\n')
        || script.contains([
            ';', '(', ')', '{', '}', '&', '|', '<', '>', '$', '`', '"', '\'', ' ',
        ])
}

/// The text of the preload file: a Bun plugin that registers one virtual module,
/// `foundry:script`, whose source is a string inside it. Nothing else a script imports
/// resolves differently, and a process the script starts does not inherit it
/// (`scriptApiPreloadSource`).
pub fn script_api_preload_source() -> String {
    format!(
        "import {{ plugin }} from 'bun';\n\
         plugin({{\n  \
           name: 'foundry-script',\n  \
           setup(build) {{\n    \
             build.module('foundry:script', () => ({{ contents: {}, loader: 'ts' }}));\n  \
           }},\n\
         }});\n",
        json_quote(MODULE_SOURCE)
    )
}

/// The preload file of a run, written on first use into the engine's part of its
/// artifact directory. Its name carries its content's tag and it arrives by rename, so
/// parallel nodes never read a partial copy (`scriptApiPreload`).
pub(crate) fn install_preload(engine_dir: &Path) -> std::io::Result<PathBuf> {
    let source = script_api_preload_source();
    let path = engine_dir
        .join("script-api")
        .join(format!("preload-{}.ts", files::content_tag(&source)));
    files::install(&path, &source, 0o644)?;
    Ok(path)
}

/// What a file name's extension says runs it (`EXTENSION_RUNTIME_MAP`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScriptRuntime {
    Bun,
    Uv,
}

fn runtime_of(path: &Path) -> Option<ScriptRuntime> {
    match path.extension()?.to_str()? {
        "ts" | "js" => Some(ScriptRuntime::Bun),
        "py" => Some(ScriptRuntime::Uv),
        _ => None,
    }
}

/// Look for the script file named `name` in `dir`, at most one folder deep. Two files of
/// that name, in any folder or extension, are an error (`scanScriptDir`).
fn scan_script_dir(
    dir: &Path,
    name: &str,
    depth: usize,
    found: &mut Option<(PathBuf, ScriptRuntime)>,
) -> Result<(), String> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(format!("{}: {error}", dir.display())),
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    // The directory's own order is not stable; a sorted walk makes the duplicate message so.
    paths.sort();
    for path in paths {
        let runtime =
            runtime_of(&path).filter(|_| path.file_stem().is_some_and(|stem| stem == name));
        // `metadata` follows links, as the reference's `stat` does. A broken entry that is
        // not the script asked for is not this lookup's concern.
        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound || runtime.is_none() => {
                continue;
            }
            Err(error) => return Err(format!("{}: {error}", path.display())),
        };
        if metadata.is_dir() {
            if depth < MAX_SCRIPT_DISCOVERY_DEPTH {
                scan_script_dir(&path, name, depth + 1, found)?;
            }
            continue;
        }
        let Some(runtime) = runtime else { continue };
        if let Some((existing, _)) = found {
            return Err(format!(
                "Duplicate script name \"{name}\": found \"{}\" and \"{}\". Script names must be unique across extensions.",
                existing.display(),
                path.display()
            ));
        }
        *found = Some((path, runtime));
    }
    Ok(())
}

/// The file of the named script: the first directory that holds one decides.
fn find_named_script(
    dirs: &[PathBuf],
    name: &str,
) -> Result<Option<(PathBuf, ScriptRuntime)>, String> {
    for dir in dirs {
        let mut found = None;
        scan_script_dir(dir, name, 0, &mut found)?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

impl Runner {
    /// Run a script node to its end: substitute its `script:` field, decide whether it is
    /// inline code or a named script, give it its environment (`INPUTS_*` from the run,
    /// from composition and from its own `with:`, the engine's variables, the host
    /// command), run it with `bun` and the `foundry:script` preload, certify its stdout
    /// against its `output_format`, and retry as its `retry:` says.
    pub async fn run_script(
        &self,
        run: &RunContext,
        spec: &ScriptSpec,
        step_env: &StepEnv,
        cancel: &CancellationToken,
        observer: Option<&NodeObserver>,
    ) -> NodeReport {
        let started = Instant::now();
        let node = &spec.node;
        let label = ExecKind::Script.label(&node.id);
        if let Err(failure) = step_env.require_needs(&node.id) {
            return failed_report(failure, started);
        }
        let scratch = match prepare_scratch(run, node, &label) {
            Ok(scratch) => scratch,
            Err(failure) => return failed_report(failure, started),
        };
        // Substitution comes first: it can turn the field into either form. Values a user
        // controls stay in the environment and are never spliced into source.
        let context = run.template_context(node, Some(&scratch), run.inputs.as_ref());
        let script = match substitute(&spec.script, Surface::Script, &context) {
            Ok(substituted) => substituted.text,
            Err(error) => return failed_report(NodeFailure::config(error.0), started),
        };
        let input_env = match input_env_vars(
            run,
            node,
            &scratch,
            spec.options.composed.as_ref(),
            Some(&spec.with),
        ) {
            Ok(env) => env,
            Err(error) => {
                // Legacy has started the node's record by then: the kind is `unknown`.
                let mut failure =
                    NodeFailure::new(NodeFailureKind::Provider(FailureClass::Unknown), error.0);
                failure.retryable = false;
                return failed_report(failure, started);
            }
        };
        let preload = match install_preload(&run.engine_dir()) {
            Ok(path) => format!("--preload={}", path.display()),
            Err(error) => {
                let message = format!(
                    "{label} could not be prepared: the foundry:script preload cannot be written: {error}"
                );
                return failed_report(NodeFailure::config(message), started);
            }
        };
        // `--no-env-file`: bun must not load a `.env` of the checkout into the script.
        // Bun reads `--preload` only where it stands here: before `-`, and after `run`.
        let (args, stdin) = if is_inline_script(&script) {
            (
                vec!["--no-env-file".to_owned(), preload, "-".to_owned()],
                Some(script.into_bytes()),
            )
        } else {
            let path = match find_named_script(&spec.script_dirs, &script) {
                Ok(Some((path, ScriptRuntime::Bun))) => path,
                Ok(Some((path, ScriptRuntime::Uv))) => {
                    let message = format!(
                        "Script node '{}': named script '{script}' is a Python script ({}); this engine runs bun scripts only.",
                        node.id,
                        path.display()
                    );
                    return failed_report(NodeFailure::config(message), started);
                }
                Ok(None) => {
                    let searched = spec
                        .script_dirs
                        .iter()
                        .map(|dir| dir.display().to_string())
                        .collect::<Vec<_>>();
                    let places = if searched.is_empty() {
                        "no script directory".to_owned()
                    } else {
                        searched.join(" or ")
                    };
                    let message = format!(
                        "Script node '{}': named script '{script}' not found in {places}",
                        node.id
                    );
                    return failed_report(NodeFailure::config(message), started);
                }
                Err(error) => {
                    let message = format!(
                        "Script node '{}': failed to discover scripts — {error}",
                        node.id
                    );
                    return failed_report(NodeFailure::config(message), started);
                }
            };
            (
                vec![
                    "--no-env-file".to_owned(),
                    "run".to_owned(),
                    preload,
                    path.to_string_lossy().into_owned(),
                ],
                None,
            )
        };
        let command = ExecCommand {
            kind: ExecKind::Script,
            program: self.config.bun.clone(),
            args,
            stdin,
            input_env,
            // Kept for parity; it only matters to a Python script, which this engine refuses.
            extra_env: vec![("PYTHONDONTWRITEBYTECODE".to_owned(), "1".to_owned())],
        };
        self.run_exec_node(&ExecRun {
            run,
            node,
            step_env,
            command,
            options: &spec.options,
            scratch,
            cancel,
            observer,
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_not_inline_code() {
        for name in ["limit", "ending", "my-script_2", "group.name"] {
            assert!(!is_inline_script(name), "{name}");
        }
        for code in [
            "console.log(1)",
            "a b",
            "x;",
            "line\nbreak",
            "$name",
            "'quoted'",
            "a|b",
            "`t`",
        ] {
            assert!(is_inline_script(code), "{code}");
        }
    }

    #[test]
    fn the_preload_registers_the_native_module() {
        let source = script_api_preload_source();
        assert!(source.starts_with(
            "import { plugin } from 'bun';\nplugin({\n  name: 'foundry-script',\n  setup(build) {\n    build.module('foundry:script', () => ({ contents: \""
        ));
        assert!(source.ends_with("\", loader: 'ts' }));\n  },\n});\n"));
        assert!(source.contains("FOUNDRY_CLI_COMMAND"));
        assert!(source.contains("export function emit"));
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("foundry-script-{name}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("{error}"));
        dir
    }

    fn touch(path: &Path) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap_or_else(|error| panic!("{error}"));
        }
        std::fs::write(path, "").unwrap_or_else(|error| panic!("{error}"));
    }

    #[test]
    fn a_named_script_is_found_nearest_first_one_folder_deep() {
        let root = scratch_dir("lookup");
        let own = root.join("workflow").join("scripts");
        let shared = root.join(".shared").join("scripts");
        touch(&shared.join("limit.ts"));
        touch(&shared.join("ending.ts"));
        touch(&own.join("group").join("ending.js"));
        touch(&own.join("group").join("deeper").join("hidden.ts"));
        touch(&own.join("notes.md"));
        let dirs = [own.clone(), shared.clone(), root.join("missing")];
        let found =
            |name: &str| find_named_script(&dirs, name).map(|found| found.map(|(path, _)| path));
        assert_eq!(found("limit"), Ok(Some(shared.join("limit.ts"))));
        assert_eq!(
            found("ending"),
            Ok(Some(own.join("group").join("ending.js"))),
            "the workflow's own script wins"
        );
        assert_eq!(
            found("hidden"),
            Ok(None),
            "two folders deep is not looked at"
        );
        assert_eq!(
            found("notes"),
            Ok(None),
            "an extension no runtime runs is not a script"
        );
        touch(&shared.join("tools").join("limit.js"));
        let duplicate = found("limit").err().unwrap_or_default();
        assert!(
            duplicate.starts_with("Duplicate script name \"limit\": found \""),
            "{duplicate}"
        );
        assert!(duplicate.ends_with("Script names must be unique across extensions."));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_preload_is_written_once_under_the_engine_directory() {
        let engine_dir = scratch_dir("preload").join(".foundry");
        let path = install_preload(&engine_dir).unwrap_or_else(|error| panic!("{error}"));
        assert!(path.starts_with(engine_dir.join("script-api")));
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        assert!(
            name.starts_with("preload-")
                && name.ends_with(".ts")
                && name.len() == "preload-.ts".len() + 16
        );
        assert_eq!(install_preload(&engine_dir).ok(), Some(path));
        let _ = std::fs::remove_dir_all(engine_dir.parent().unwrap_or(&engine_dir));
    }
}
