//! FreeHand (`freehand`) as a plan agent or chief, in its interactive terminal UI.
//!
//! FreeHand keeps its settings and its credentials in one home, `~/.freehand` or `$FREEHAND_HOME`, and saves
//! `auth.json` by renaming a new file over it, which replaces a symlink rather than writing through it. A ChatGPT
//! sign-in rotates its refresh token, so a relocated home would leave the person's own `auth.json` holding a
//! revoked token. The session therefore runs on the person's own home, untouched, and only the ATOMICS MCP server
//! gets a home of its own: a private directory for this PTY whose `config.json` lists that server and nothing
//! else, reached through a small launcher that runs `freehand mcp` with `FREEHAND_HOME` pointing there. FreeHand
//! reaches every MCP server from its bash tool that way, so the model is told the launcher's commands in its first
//! message. Nothing under `~/.freehand` is read or written by ATOMICS.
use serde_json::json;
use std::path::{Path, PathBuf};

/// The launcher the model runs as `<launcher> tools atomics` and `<launcher> call atomics NAME '<json>'`.
const LAUNCHER: &str = "atomics-mcp";
/// The MCP home the launcher gives `freehand mcp`, inside the PTY's private directory.
const MCP_HOME: &str = "mcp-home";

pub(super) struct Prepared {
    /// Removed with the PTY.
    pub profile: tempfile::TempDir,
    pub launcher: PathBuf,
}

/// Make the private directory for this PTY in `parent` ([`crate::lifecycle::LAUNCH_DIR`]): an MCP home whose
/// `config.json` names the ATOMICS server, and the launcher that runs `program mcp` against it.
pub(super) fn prepare(
    parent: &Path,
    program: &str,
    executable: &str,
    mut env: serde_json::Value,
    chief: bool,
) -> std::io::Result<Prepared> {
    use std::os::unix::fs::PermissionsExt;
    atomics_core::store::private_dir(parent)?;
    let profile = tempfile::Builder::new().prefix("atomics-freehand-").tempdir_in(parent)?;
    let home = profile.path().join(MCP_HOME);
    atomics_core::store::private_dir(&home)?;
    let role = if chief { "--chief" } else { "--agent" };
    if chief && let Some(map) = env.as_object_mut() {
        map.insert("ATOMICS_CHIEF_PROVIDER".into(), "freehand".into());
    }
    let server = json!({ "command": executable, "args": ["mcp", role], "env": env });
    let config = json!({ "mcp_servers": { "atomics": server } });
    atomics_core::store::write_private(&home.join("config.json"), config.to_string().as_bytes())?;
    let launcher = profile.path().join(LAUNCHER);
    let script = format!(
        "#!/bin/sh\nFREEHAND_HOME={} exec {} mcp \"$@\"\n",
        shell_quote(&home.to_string_lossy()),
        shell_quote(program)
    );
    atomics_core::store::write_private(&launcher, script.as_bytes())?;
    std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o700))?;
    Ok(Prepared { profile, launcher })
}

/// What the model is told first: how to reach ATOMICS's tools, then for a chief its instructions, then the prompt.
pub(super) fn first_message(launcher: &Path, instructions: Option<&str>, prompt: Option<&str>) -> String {
    let tools = shell_quote(&launcher.to_string_lossy());
    let mut text = format!(
        "This session runs inside ATOMICS. Its tools (atomics_report, atomics_note and the others named below) are \
         on the MCP server `atomics`, which you reach from bash: `{tools} tools atomics` lists them, \
         `{tools} tools atomics NAME` shows one with its input schema, and `{tools} call atomics NAME '<JSON \
         arguments>'` calls it. A call that waits, such as atomics_wait, returns within its own time limit."
    );
    if let Some(instructions) = instructions {
        text.push_str("\n\n");
        text.push_str(instructions);
    }
    text.push_str("\n\n");
    match prompt {
        Some(prompt) => text.push_str(prompt),
        None if instructions.is_some() => text.push_str("Wait for the user's first message. Reply only: Ready."),
        None => text.push_str("Wait for the user's message. Reply only: Ready."),
    }
    text
}

/// FreeHand takes `--model` and `--effort`. A task's arguments may carry them as another CLI spells them (`-m`,
/// `--reasoning-effort`, or Codex's `-c model_reasoning_effort=…`); those become FreeHand's flags, the rest stay.
pub(super) fn task_args(args: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut words = args.iter();
    while let Some(word) = words.next() {
        match word.as_str() {
            "-m" => {
                out.push("--model".into());
                out.extend(words.next().cloned());
            }
            "--reasoning-effort" => {
                out.push("--effort".into());
                out.extend(words.next().cloned());
            }
            "-c" | "--config" => match words.next() {
                Some(setting) if setting.starts_with("model_reasoning_effort=") => {
                    let value = setting["model_reasoning_effort=".len()..].trim_matches(['"', '\'']);
                    out.extend(["--effort".into(), value.to_string()]);
                }
                Some(setting) if setting.starts_with("model=") => {
                    let value = setting["model=".len()..].trim_matches(['"', '\'']);
                    out.extend(["--model".into(), value.to_string()]);
                }
                Some(setting) => out.extend([word.clone(), setting.clone()]),
                None => out.push(word.clone()),
            },
            _ => {
                if let Some(value) = word.strip_prefix("-m=") {
                    out.push(format!("--model={value}"));
                } else if let Some(value) = word.strip_prefix("--reasoning-effort=") {
                    out.push(format!("--effort={value}"));
                } else {
                    out.push(word.clone());
                }
            }
        }
    }
    out
}

/// How FreeHand continues a conversation: `-c` for the latest in this folder, `--resume=ID` for one by its ID.
pub(super) fn resume_args(id: &str) -> Vec<String> {
    if id.is_empty() { vec!["-c".into()] } else { vec![format!("--resume={id}")] }
}

/// The first message as FreeHand's command line reads it: a word that starts with `-` would be taken for an option.
pub(super) fn positional(text: &str) -> String {
    if text.starts_with('-') { format!(" {text}") } else { text.to_string() }
}

fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|w| w.to_string()).collect()
    }

    #[test]
    fn prepare_writes_a_private_mcp_home_and_launcher_and_never_the_users_home() {
        use std::os::unix::fs::PermissionsExt;
        let parent = crate::test_support::tempdir().unwrap();
        let env =
            json!({"ATOMICS_PANE": "pane-1", "ATOMICS_SOCKET": "/tmp/test.sock", "ATOMICS_NOTE_CAPABILITY": "cap"});
        let prepared = prepare(parent.path(), "/opt/tools/freehand", "/bin/atomics", env.clone(), false).unwrap();
        let home = prepared.profile.path().join(MCP_HOME);
        let config: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join("config.json")).unwrap()).unwrap();
        let server = &config["mcp_servers"]["atomics"];
        assert_eq!(server["command"], "/bin/atomics");
        assert_eq!(server["args"], json!(["mcp", "--agent"]));
        assert_eq!(server["env"], env, "a task agent's server is not a chief's");
        assert_eq!(config.as_object().unwrap().len(), 1, "only the server: no trust, hooks or credentials");
        assert!(!home.join("auth.json").exists());
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&home), 0o700);
        assert_eq!(mode(&home.join("config.json")) & 0o077, 0);
        assert_eq!(mode(&prepared.launcher), 0o700);
        let script = std::fs::read_to_string(&prepared.launcher).unwrap();
        assert_eq!(
            script,
            format!("#!/bin/sh\nFREEHAND_HOME='{}' exec '/opt/tools/freehand' mcp \"$@\"\n", home.display())
        );

        let chief = prepare(parent.path(), "freehand", "/bin/atomics", env, true).unwrap();
        let config: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(chief.profile.path().join(MCP_HOME).join("config.json")).unwrap(),
        )
        .unwrap();
        let server = &config["mcp_servers"]["atomics"];
        assert_eq!(server["args"], json!(["mcp", "--chief"]));
        assert_eq!(server["env"]["ATOMICS_CHIEF_PROVIDER"], "freehand");

        let profile = prepared.profile.path().to_path_buf();
        drop(prepared);
        assert!(!profile.exists(), "the private directory goes with the PTY");
    }

    #[test]
    fn launcher_reaches_freehand_mcp_with_its_own_home() {
        let parent = crate::test_support::tempdir().unwrap();
        let bin = crate::test_support::tempdir().unwrap();
        let fake = bin.path().join("freehand");
        std::fs::write(&fake, "#!/bin/sh\nprintf '%s|' \"$FREEHAND_HOME\" \"$@\"\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
        let prepared = prepare(parent.path(), &fake.to_string_lossy(), "/bin/atomics", json!({}), false).unwrap();
        let output = std::process::Command::new(&prepared.launcher)
            .args(["call", "atomics", "atomics_report", "{\"status\": \"it's done\"}"])
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            format!(
                "{}|mcp|call|atomics|atomics_report|{{\"status\": \"it's done\"}}|",
                prepared.profile.path().join(MCP_HOME).display()
            )
        );
    }

    #[test]
    fn first_message_names_the_launcher_then_instructions_then_the_prompt() {
        let launcher = Path::new("/state/launch/atomics-freehand-x/atomics-mcp");
        let task = first_message(launcher, None, Some("Fix the parser."));
        assert!(task.contains("'/state/launch/atomics-freehand-x/atomics-mcp' call atomics NAME"));
        assert!(task.ends_with("\n\nFix the parser."));
        let chief = first_message(launcher, Some("Chief rules"), None);
        let rules = chief.find("Chief rules").unwrap();
        assert!(chief.find("tools atomics").unwrap() < rules);
        assert!(chief.ends_with("Wait for the user's first message. Reply only: Ready."));
        let quoted = first_message(Path::new("/it's/atomics-mcp"), None, None);
        assert!(quoted.contains("'/it'\\''s/atomics-mcp' tools atomics"));
    }

    #[test]
    fn task_args_become_freehands_model_and_effort_flags() {
        assert_eq!(task_args(&words(&["--model", "gpt-6-astra"])), words(&["--model", "gpt-6-astra"]));
        assert_eq!(task_args(&words(&["-m", "gpt-6-astra"])), words(&["--model", "gpt-6-astra"]));
        assert_eq!(task_args(&words(&["-m=gpt-6-astra"])), words(&["--model=gpt-6-astra"]));
        assert_eq!(
            task_args(&words(&["-m", "gpt-6-astra", "-c", "model_reasoning_effort=\"xhigh\""])),
            words(&["--model", "gpt-6-astra", "--effort", "xhigh"])
        );
        assert_eq!(task_args(&words(&["-c", "model='gpt-6-astra'"])), words(&["--model", "gpt-6-astra"]));
        assert_eq!(task_args(&words(&["--reasoning-effort", "high"])), words(&["--effort", "high"]));
        assert_eq!(task_args(&words(&["--reasoning-effort=low"])), words(&["--effort=low"]));
        assert_eq!(task_args(&words(&["--effort", "max", "--fast"])), words(&["--effort", "max", "--fast"]));
        assert_eq!(task_args(&words(&["-c", "other=1"])), words(&["-c", "other=1"]));
        assert!(task_args(&[]).is_empty());
    }

    #[test]
    fn resume_and_positional_follow_freehands_command_line() {
        assert_eq!(resume_args(""), ["-c"]);
        assert_eq!(resume_args("0a1b2c"), ["--resume=0a1b2c"]);
        assert_eq!(positional("--help me"), " --help me");
        assert_eq!(positional("Fix it"), "Fix it");
    }
}
