use std::path::{Path, PathBuf};

use crate::files;
use crate::host::bridge::{self, Bridge};
use crate::host::{HostCaller, HostCli};
use crate::template::shell_quote;
use crate::value::Json;

/// The names a step calls the host by: the original, which the pack's prompts and scripts
/// use, and this engine's own.
const SHIM_NAMES: [&str; 1] = ["foundry"];

/// A node attempt's way to the host. It lives as long as the attempt's process.
pub(crate) struct HostSession {
    /// The variables the process gets on top of every other: `FOUNDRY_CLI_COMMAND`, and
    /// `PATH` when there is a host.
    pub(crate) env: Vec<(String, String)>,
    _bridge: Option<Bridge>,
}

/// Where the host files of a run go and what runs the bridge client.
pub(crate) struct HostSetup<'a> {
    /// The engine's part of the run's artifact directory.
    pub(crate) engine_dir: &'a Path,
    /// The `bun` executable that runs the bridge client.
    pub(crate) bun: &'a Path,
    /// Where bridge sockets are made; the system's temporary directory when `None`.
    pub(crate) socket_dir: Option<&'a Path>,
    /// The `PATH` the step would have without a host.
    pub(crate) base_path: Option<&'a str>,
}

impl HostSession {
    /// Prepare the host for one attempt of `caller`. The error is a sentence for the
    /// node's failure.
    pub(crate) fn open(
        host: &HostCli,
        caller: HostCaller,
        setup: &HostSetup<'_>,
    ) -> Result<Self, String> {
        let (argv, bridge) = match host {
            // An empty command, as a legacy container run gets: host calls then say why.
            HostCli::None => {
                return Ok(Self {
                    env: vec![("FOUNDRY_CLI_COMMAND".to_owned(), String::new())],
                    _bridge: None,
                });
            }
            HostCli::Command(argv) => {
                // The shim goes first on PATH: a bare `foundry` there would run itself.
                if !argv
                    .first()
                    .is_some_and(|program| Path::new(program).is_absolute())
                {
                    return Err(
                        "the host command must start with the absolute path of its executable"
                            .to_owned(),
                    );
                }
                (argv.clone(), None)
            }
            HostCli::Bridge(script_host) => {
                let temp = std::env::temp_dir();
                let bridge = Bridge::open(
                    script_host.clone(),
                    caller,
                    setup.socket_dir.unwrap_or(&temp),
                )
                .map_err(|error| format!("the host bridge could not listen: {error}"))?;
                let client = bridge::install_client(setup.engine_dir).map_err(|error| {
                    format!("the host bridge client could not be written: {error}")
                })?;
                let argv = vec![
                    setup.bun.to_string_lossy().into_owned(),
                    // Bun must not load a `.env` from whatever directory the step is in.
                    "--no-env-file".to_owned(),
                    client.to_string_lossy().into_owned(),
                    "--socket".to_owned(),
                    bridge.socket().to_string_lossy().into_owned(),
                ];
                (argv, Some(bridge))
            }
        };
        let command =
            Json::Array(argv.iter().map(|part| Json::from(part.as_str())).collect()).to_json_text();
        let shim_dir = install_shims(setup.engine_dir, &argv, &command)
            .map_err(|error| format!("the host command shim could not be written: {error}"))?;
        let shim = shim_dir.to_string_lossy().into_owned();
        // An entry already first is not added again, so a nested run does not stack it.
        let path = match setup.base_path.filter(|base| !base.is_empty()) {
            None => shim,
            Some(base) if base.split(':').next() == Some(shim.as_str()) => base.to_owned(),
            Some(base) => format!("{shim}:{base}"),
        };
        Ok(Self {
            env: vec![
                ("FOUNDRY_CLI_COMMAND".to_owned(), command),
                ("PATH".to_owned(), path),
            ],
            _bridge: bridge,
        })
    }
}

/// Write the shims that run `argv` and return their directory. The directory is named
/// after the command, so two attempts with different sockets never share one.
fn install_shims(engine_dir: &Path, argv: &[String], command: &str) -> std::io::Result<PathBuf> {
    let directory = engine_dir.join("bin").join(files::content_tag(command));
    let quoted = argv
        .iter()
        .map(|part| shell_quote(part))
        .collect::<Vec<_>>()
        .join(" ");
    // The argv is baked in: `sh` has no JSON parser to read FOUNDRY_CLI_COMMAND with.
    let script = format!(
        "#!/bin/sh\n\
         # Host command shim of a zerolux-foundry run: runs the engine that started the run,\n\
         # not whatever `foundry` comes later on PATH.\n\
         exec {quoted} \"$@\"\n"
    );
    for name in SHIM_NAMES {
        files::install(&directory.join(name), &script, 0o755)?;
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caller() -> HostCaller {
        HostCaller {
            run_id: "run-1".to_owned(),
            node_id: "node".to_owned(),
            node_path: "node".to_owned(),
            invocation: "inv".to_owned(),
            attempt: 1,
        }
    }

    fn value<'a>(session: &'a HostSession, key: &str) -> Option<&'a str> {
        session
            .env
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn without_a_host_the_command_is_empty() {
        let engine_dir =
            std::env::temp_dir().join(format!("foundry-session-{}", uuid::Uuid::new_v4()));
        let setup = HostSetup {
            engine_dir: &engine_dir,
            bun: Path::new("bun"),
            socket_dir: None,
            base_path: Some("/bin"),
        };
        let session = HostSession::open(&HostCli::None, caller(), &setup)
            .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(value(&session, "FOUNDRY_CLI_COMMAND"), Some(""));
        assert_eq!(value(&session, "PATH"), None);
        assert!(!engine_dir.exists());
    }

    #[test]
    fn a_host_command_is_published_and_shimmed_first_on_the_path() {
        let engine_dir =
            std::env::temp_dir().join(format!("foundry-session-{}", uuid::Uuid::new_v4()));
        let setup = HostSetup {
            engine_dir: &engine_dir,
            bun: Path::new("bun"),
            socket_dir: None,
            base_path: Some("/usr/bin:/bin"),
        };
        let host = HostCli::Command(vec![
            "/opt/foundry/bin/foundry".to_owned(),
            "it's".to_owned(),
        ]);
        let session =
            HostSession::open(&host, caller(), &setup).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            value(&session, "FOUNDRY_CLI_COMMAND"),
            Some(r#"["/opt/foundry/bin/foundry","it's"]"#)
        );
        let path = value(&session, "PATH").unwrap_or_default().to_owned();
        let (shim_dir, rest) = path.split_once(':').unwrap_or_default();
        assert_eq!(rest, "/usr/bin:/bin");
        for name in SHIM_NAMES {
            let script =
                std::fs::read_to_string(Path::new(shim_dir).join(name)).unwrap_or_default();
            assert!(
                script.ends_with("exec '/opt/foundry/bin/foundry' 'it'\\''s' \"$@\"\n"),
                "{script}"
            );
        }
        // A step that already has the shim first keeps one entry.
        let nested = HostSetup {
            base_path: Some(&path),
            ..setup
        };
        let again =
            HostSession::open(&host, caller(), &nested).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(value(&again, "PATH"), Some(path.as_str()));
        let relative = HostCli::Command(vec!["foundry".to_owned()]);
        assert!(HostSession::open(&relative, caller(), &nested).is_err());
        let _ = std::fs::remove_dir_all(&engine_dir);
    }
}
