//! End-to-end check against the real `dsh` CLI, when it is installed.
//!
//! The unit tests drive the logic with the SDK's mock host, which never
//! spawns anything. This test instead runs the same command line the plugin
//! builds against the machine's own `dsh`, so the argv, stdin framing and
//! JSON-stream parsing are exercised for real. It is skipped when `dsh` is
//! not on PATH.

use std::process::{Command, Stdio};

use openidea_plugin_agent_gui::agents::{self, Permission, Prompt};

/// The `dsh` launcher, resolved from PATH.
fn dsh_path() -> Option<std::path::PathBuf> {
    Command::new("dsh")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
        .then(|| std::path::PathBuf::from("dsh"))
}

#[test]
fn real_dsh_turn_is_parsed() {
    let Some(dsh) = dsh_path() else {
        eprintln!("skipping: dsh is not installed");
        return;
    };
    let spec = agents::spec("dsh").expect("dsh is a supported agent");
    let (args, stdin_prompt) = agents::args(
        spec,
        Permission::WorkspaceWrite,
        None,
        None,
        None,
        None,
        None,
        Prompt::Arg("ping"),
    );
    assert!(stdin_prompt, "dsh reads the task from stdin");

    let mut child = Command::new(&dsh)
        .args(&args)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dsh");
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin
            .write_all(b"Reply with the single word: pong")
            .expect("write prompt");
    }
    let output = child.wait_with_output().expect("dsh finishes");

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let mut events = Vec::new();
    for line in stdout.lines() {
        events.extend(openidea_plugin_agent_gui::parsers::parse_line(
            spec.dialect,
            line,
        ));
    }

    // A configured machine answers; a machine without a model credential
    // reports the error through the same stream instead.
    let reported = !events.is_empty() || !stderr.trim().is_empty();
    assert!(
        reported,
        "dsh printed neither events nor diagnostics:\nstdout: {stdout}\nstderr: {stderr}"
    );

    if !events.is_empty() {
        assert!(
            events
                .iter()
                .any(|e| matches!(e, openidea_plugin_agent_gui::parsers::Event::Done { .. })),
            "a finished dsh run ends with a final event: {events:?}"
        );
    }
}
