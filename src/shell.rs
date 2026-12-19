//! Runs agent CLIs and npm through a user-approved shell program.
//!
//! The plugin declares only the generic shell capabilities (`process:bash`,
//! `process:zsh`, `process:powershell`, `process:pwsh`, `process:cmd`) instead
//! of one `process:<agent>` grant per CLI. Introducing another agent CLI or
//! moving npm to another tool no longer needs a manifest permission change.
//!
//! Unix shells use `sh -c 'exec "$@"' <name> <program> <args…>`, so the target
//! and its arguments never pass through shell word parsing. Windows launches
//! PowerShell (or pwsh) with a small script that runs executables directly and
//! passes batch launchers a cmd.exe command line encoded for cmd's parser and
//! delivered through environment variables, so quotes, backslashes, `%`, `&`,
//! `|`, `<`, `>` and `^` in model prompts and paths cannot be reinterpreted as
//! commands. `cmd` is the last Windows fallback when no PowerShell grant is
//! available; it uses the same encoded environment-variable command line.

use crate::agents;
use openidea_plugin::host::{self, Command};
use openidea_plugin::{Error, ProcessOutput};

/// The machine family of the project's path: the host hands paths in IPC
/// form, so a drive letter or UNC prefix is the reliable Windows marker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Unix,
    Windows,
}

pub fn platform(project: Option<&str>) -> Platform {
    // Installs and version listings can run from a panel whose project was
    // just closed; the plugin's own directory is on the same machine and
    // gives the same path family then.
    let fallback = if project.is_none() { host::fs::plugin_dir().ok() } else { None };
    match project.or(fallback.as_deref()) {
        Some(root) if agents::is_windows_path(root) => Platform::Windows,
        _ => Platform::Unix,
    }
}

/// A shell program the plugin may be granted. One of these is picked per
/// platform, falling back through the list when a grant or executable is
/// unavailable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellKind {
    Bash,
    Zsh,
    PowerShell,
    Pwsh,
    Cmd,
}

impl ShellKind {
    pub fn candidates(platform: Platform) -> &'static [ShellKind] {
        match platform {
            Platform::Unix => &[ShellKind::Bash, ShellKind::Zsh],
            Platform::Windows => &[ShellKind::PowerShell, ShellKind::Pwsh, ShellKind::Cmd],
        }
    }

    pub fn program(self) -> &'static str {
        match self {
            ShellKind::Bash => "bash",
            ShellKind::Zsh => "zsh",
            ShellKind::PowerShell => "powershell",
            ShellKind::Pwsh => "pwsh",
            ShellKind::Cmd => "cmd",
        }
    }

    fn uses_script(self) -> bool {
        matches!(self, ShellKind::PowerShell | ShellKind::Pwsh)
    }
}

/// The PowerShell launcher written into the plugin's private directory. It
/// receives the target and its arguments via `-File` (which preserves every
/// argument, including newlines and quotes). Executables are started directly
/// with MSVC argument quoting; `.cmd`/`.bat` launchers go through `cmd.exe`
/// with an argument encoding that keeps quotes, backslashes, `%`, `&`, `|`,
/// `<`, `>` and `^` from being reinterpreted, delivered through an environment
/// variable so cmd never parses a command line built from unescaped text.
pub const WINDOWS_SCRIPT: &str = r##"$ErrorActionPreference = 'Stop'
if ($args.Count -lt 1) { exit 2 }
$target = [string]$args[0]
$rest = @($args | Select-Object -Skip 1)
function Escape-WinArg([string]$value) {
  if ($value.Length -eq 0) { return '""' }
  $escaped = [regex]::Replace($value, '(\\*)"', '$1$1\"')
  $escaped = [regex]::Replace($escaped, '(\\*)\z', '$1$1')
  return '"' + $escaped + '"'
}
function Escape-CmdArg([string]$value) {
  $escaped = [regex]::Replace($value, '(\\*)"', '$1$1""')
  $escaped = [regex]::Replace($escaped, '(\\*)\z', '$1$1')
  return $escaped
}
$resolved = $target
$found = Get-Command -Name $target -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if ($null -ne $found) { $resolved = [string]$found.Source }
$isBatch = $resolved -match '(?i)\.(cmd|bat)$'
$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.UseShellExecute = $false
# CreateNoWindow must stay false: on Windows PowerShell 5.1 (.NET Framework)
# setting it to true starts the child without the parent's standard handles, so
# its stdout/stderr and stdin pipe disappear (probes see an empty version and
# agent turns hang waiting for the prompt). The host already starts this
# PowerShell hidden, so the child inherits a hidden console and no window appears.
$psi.CreateNoWindow = $false
if ($isBatch) {
  foreach ($part in @($resolved) + $rest) {
    $text = [string]$part
    if ($text.Contains("`r") -or $text.Contains("`n")) {
      [Console]::Error.WriteLine('agent-gui: batch file arguments are invalid (a line break cannot pass through cmd.exe)')
      exit 1
    }
  }
  $parts = New-Object System.Collections.Generic.List[string]
  $parts.Add('"' + (Escape-CmdArg $resolved) + '"')
  foreach ($argument in $rest) {
    $parts.Add('"' + (Escape-CmdArg ([string]$argument)) + '"')
  }
  [Environment]::SetEnvironmentVariable('OPENIDEA_AGENT_GUI_CMD', ($parts -join ' '))
  $psi.FileName = $env:ComSpec
  if (-not $psi.FileName) { $psi.FileName = Join-Path $env:SystemRoot 'System32\cmd.exe' }
  $psi.Arguments = '/d /s /c %OPENIDEA_AGENT_GUI_CMD%'
} else {
  $psi.FileName = $resolved
  $escaped = @()
  foreach ($argument in $rest) { $escaped += (Escape-WinArg ([string]$argument)) }
  $psi.Arguments = ($escaped -join ' ')
}
try {
  $process = [System.Diagnostics.Process]::Start($psi)
} catch {
  [Console]::Error.WriteLine($_.Exception.Message)
  exit 1
}
$process.WaitForExit()
exit $process.ExitCode
"##;

/// The plugin-private script path, written before launching a PowerShell
/// wrapper. `host::fs::plugin_dir` needs no capability.
fn windows_script_path() -> Result<String, Error> {
    let dir = host::fs::plugin_dir()?;
    let path = std::path::Path::new(&dir)
        .join("agent-gui-shell.ps1")
        .to_string_lossy()
        .into_owned();
    host::fs::write_file(&path, WINDOWS_SCRIPT)?;
    Ok(path)
}

/// Encodes one argument for a command line parsed by `cmd.exe` (and later by
/// the target's C runtime). cmd has no backslash escape: a `"` always toggles
/// quoting. Doubling every quote (`""`) keeps the surrounding text quoted
/// while the target still receives one literal quote; backslashes before a
/// quote and at the end are doubled so the target's parser sees them as data.
fn escape_cmd_arg(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut slashes = 0usize;
    for ch in value.chars() {
        if ch == '\\' {
            slashes += 1;
            continue;
        }
        if ch == '"' {
            for _ in 0..slashes * 2 {
                out.push('\\');
            }
            out.push_str("\"\"");
            slashes = 0;
            continue;
        }
        for _ in 0..slashes {
            out.push('\\');
        }
        out.push(ch);
        slashes = 0;
    }
    for _ in 0..slashes * 2 {
        out.push('\\');
    }
    out
}

/// Builds a cmd.exe command line for `target` where every argument is quoted
/// and encoded for cmd's parser. Newlines cannot be carried through cmd.exe
/// (and a batch launcher refuses them anyway), so they are rejected here.
fn cmd_line(target: &Command) -> Result<String, Error> {
    let invalid = |text: &str| {
        text.contains('\r') || text.contains('\n')
    };
    if invalid(&target.program) || target.args.iter().any(|arg| invalid(arg)) {
        return Err(Error::Invalid(
            "batch file arguments are invalid: a line break cannot pass through cmd.exe".into(),
        ));
    }
    let mut line = format!("\"{}\"", escape_cmd_arg(&target.program));
    for arg in &target.args {
        line.push(' ');
        line.push('"');
        line.push_str(&escape_cmd_arg(arg));
        line.push('"');
    }
    Ok(line)
}

/// Splits the encoded command line into environment-variable-sized chunks so
/// it fits the host's 4 KiB value limit; cmd expands the variables back into
/// one command string before parsing it.
fn env_chunks(line: &str) -> Vec<String> {
    const MAX_BYTES: usize = 4000;
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < line.len() {
        let mut end = (start + MAX_BYTES).min(line.len());
        while end > start && !line.is_char_boundary(end) {
            end -= 1;
        }
        chunks.push(line[start..end].to_owned());
        start = end;
    }
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    chunks
}

/// The environment variable names and the `/C` argument that expands them
/// back into the encoded command line.
fn cmd_env_prefix(index: usize) -> String {
    format!("OPENIDEA_AGENT_GUI_CMD_{index}")
}

/// Wraps `target` in one shell invocation for `kind`.
fn wrapped(kind: ShellKind, target: &Command, script_path: Option<&str>) -> Result<Command, Error> {
    let mut out = Command::new(kind.program());
    out.env = target.env.clone();
    let mut args: Vec<String> = Vec::new();
    match kind {
        ShellKind::Bash | ShellKind::Zsh => {
            args.extend([
                "-c".into(),
                "exec \"$@\"".into(),
                "agent-gui".into(),
                target.program.clone(),
            ]);
            args.extend(target.args.iter().cloned());
        }
        ShellKind::PowerShell | ShellKind::Pwsh => {
            args.extend([
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-ExecutionPolicy".into(),
                "Bypass".into(),
                "-File".into(),
                script_path.unwrap_or_default().to_owned(),
                target.program.clone(),
            ]);
            args.extend(target.args.iter().cloned());
        }
        ShellKind::Cmd => {
            let line = cmd_line(target)?;
            let chunks = env_chunks(&line);
            // The host allows 64 added variables in total; leave room for the
            // target's own environment (provider keys and the like).
            if out.env.len() + chunks.len() > 64 {
                return Err(Error::Invalid(
                    "the command line is too long to pass through cmd.exe".into(),
                ));
            }
            let mut expansion = String::new();
            for (index, chunk) in chunks.into_iter().enumerate() {
                let name = cmd_env_prefix(index);
                expansion.push('%');
                expansion.push_str(&name);
                expansion.push('%');
                out.env.push((name, chunk));
            }
            args.extend(["/D".into(), "/S".into(), "/C".into(), expansion]);
        }
    }
    out.args = args;
    Ok(out)
}

fn first_denied(errors: &[Error]) -> Error {
    errors
        .iter()
        .find(|e| matches!(e, Error::Denied(_)))
        .or_else(|| errors.first())
        .cloned()
        .unwrap_or_else(|| Error::Failed("no shell program is available".into()))
}

/// Runs `target` to its end through the first working shell candidate.
pub fn run_command(
    platform: Platform,
    target: &Command,
    project: Option<&openidea_plugin::Project>,
    stdin: Option<&str>,
) -> Result<ProcessOutput, Error> {
    let mut errors: Vec<Error> = Vec::new();
    for &kind in ShellKind::candidates(platform) {
        let script = if kind.uses_script() {
            match windows_script_path() {
                Ok(path) => Some(path),
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            }
        } else {
            None
        };
        let cmd = match wrapped(kind, target, script.as_deref()) {
            Ok(cmd) => cmd,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        match host::run_command(&cmd, project, stdin) {
            Ok(output) => return Ok(output),
            Err(error) => errors.push(error),
        }
    }
    Err(first_denied(&errors))
}

/// Convenience form for callers with plain program + argument strings.
pub fn run_process(
    platform: Platform,
    program: &str,
    args: &[String],
    stdin: Option<&str>,
) -> Result<ProcessOutput, Error> {
    let target = Command::new(program).args(args);
    run_command(platform, &target, None, stdin)
}

/// The command that locates every executable named `program` on PATH, in
/// resolution order. Kept separate from running it so a caller can poll it
/// asynchronously instead of blocking the plugin actor.
pub fn locate_command(platform: Platform, program: &str) -> Command {
    match platform {
        Platform::Windows => Command::new("where.exe").args([program.to_owned()]),
        // POSIX `command -v` prints only the first match; walk PATH instead so
        // every Node/npm installation that has a same-named launcher is found.
        // The wrapper passes the program as `$1`, keeping it out of shell parsing.
        Platform::Unix => Command::new("sh").args([
            "-c".into(),
            r#"IFS=:; for d in $PATH; do p="${d:-.}/$1"; if [ -f "$p" ] && [ -x "$p" ]; then printf '%s\n' "$p"; fi; done"#.into(),
            "agent-gui".into(),
            program.to_owned(),
        ]),
    }
}

/// Parses the path lines a `locate_command` prints.
pub fn parse_located_paths(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .map(|line| line.trim_matches('"'))
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Starts `target` behind a child handle through the first working shell.
pub fn start(
    platform: Platform,
    target: &Command,
    project: Option<&openidea_plugin::Project>,
) -> Result<host::Child, Error> {
    let mut errors: Vec<Error> = Vec::new();
    for &kind in ShellKind::candidates(platform) {
        let script = if kind.uses_script() {
            match windows_script_path() {
                Ok(path) => Some(path),
                Err(error) => {
                    errors.push(error);
                    continue;
                }
            }
        } else {
            None
        };
        let cmd = match wrapped(kind, target, script.as_deref()) {
            Ok(cmd) => cmd,
            Err(error) => {
                errors.push(error);
                continue;
            }
        };
        match host::start(&cmd, project) {
            Ok(child) => return Ok(child),
            Err(error) => errors.push(error),
        }
    }
    Err(first_denied(&errors))
}

/// The `process:<program>` capability named in a host refusal, when present.
/// Used so refusal notices point at the shell permission (e.g.
/// `process:bash`) rather than the agent CLI it wraps.
pub fn named_capability(error: &Error) -> Option<String> {
    let text = match error {
        Error::Denied(text) | Error::Failed(text) => text,
        _ => return None,
    };
    let start = text.find("process:")? + "process:".len();
    let rest = &text[start..];
    let end = rest
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
        .unwrap_or(rest.len());
    (end > 0).then(|| format!("process:{}", &rest[..end]))
}

/// Whether a capability names one of the shell programs this module runs.
/// A refusal for one of these means the agent's own install state is unknown:
/// the shell could not start at all.
pub fn is_shell_capability(capability: &str) -> bool {
    capability.strip_prefix("process:").is_some_and(|program| {
        [Platform::Unix, Platform::Windows]
            .into_iter()
            .flat_map(ShellKind::candidates)
            .any(|kind| kind.program() == program)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_wrappers_keep_the_target_and_arguments_out_of_shell_parsing() {
        let target = Command::new("claude").args(["--model".to_owned(), "a & b `c`".to_owned()]);
        let bash = wrapped(ShellKind::Bash, &target, None).unwrap();
        assert_eq!(bash.program, "bash");
        assert_eq!(
            bash.args,
            ["-c", "exec \"$@\"", "agent-gui", "claude", "--model", "a & b `c`"]
        );
        let zsh = wrapped(ShellKind::Zsh, &target, None).unwrap();
        assert_eq!(zsh.program, "zsh");
        assert_eq!(zsh.args[1], "exec \"$@\"");
    }

    #[test]
    fn windows_script_keeps_the_child_standard_handles_under_powershell_5() {
        // Windows PowerShell 5.1 loses the child's stdout/stderr/stdin when
        // ProcessStartInfo.CreateNoWindow is true (only PowerShell 7 keeps the
        // handles), so the launcher must leave it false.
        assert!(
            WINDOWS_SCRIPT.contains("$psi.CreateNoWindow = $false"),
            "the child must inherit the shell's standard handles on PowerShell 5.1"
        );
        assert!(!WINDOWS_SCRIPT.contains("$psi.CreateNoWindow = $true"));
    }

    #[test]
    fn powershell_wrappers_pass_the_script_and_target_arguments() {
        let target = Command::new("claude")
            .arg("--version")
            .env("ANTHROPIC_API_KEY", "sk-test");
        let ps = wrapped(ShellKind::PowerShell, &target, Some("C:/plugin/shell.ps1")).unwrap();
        assert_eq!(ps.program, "powershell");
        assert_eq!(
            ps.args,
            [
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                "C:/plugin/shell.ps1",
                "claude",
                "--version"
            ]
        );
        assert_eq!(ps.env, target.env);
        let pwsh = wrapped(ShellKind::Pwsh, &target, Some("C:/plugin/shell.ps1")).unwrap();
        assert_eq!(pwsh.program, "pwsh");
    }

    #[test]
    fn cmd_wrappers_deliver_the_encoded_line_through_environment_variables() {
        let target = Command::new("opencode").args([
            "run".to_owned(),
            "a\" & calc & \"b".to_owned(),
            "100%PATH%".to_owned(),
            "tail\\".to_owned(),
        ]);
        let cmd = wrapped(ShellKind::Cmd, &target, None).unwrap();
        assert_eq!(cmd.program, "cmd");
        assert_eq!(cmd.args[0..3], ["/D", "/S", "/C"]);
        assert_eq!(cmd.args[3], "%OPENIDEA_AGENT_GUI_CMD_0%");
        assert_eq!(cmd.env.len(), 1);
        assert_eq!(
            cmd.env[0],
            (
                "OPENIDEA_AGENT_GUI_CMD_0".to_owned(),
                "\"opencode\" \"run\" \"a\"\" & calc & \"\"b\" \"100%PATH%\" \"tail\\\\\"".to_owned()
            )
        );
    }

    #[test]
    fn cmd_line_rejects_line_breaks() {
        let target = Command::new("opencode").arg("line1\nline2");
        let error = cmd_line(&target).unwrap_err();
        assert!(agents::batch_argument_rejection(&error), "{error}");
    }

    #[test]
    fn long_cmd_lines_are_split_into_environment_sized_chunks() {
        let line = "é".repeat(5000);
        let chunks = env_chunks(&line);
        assert!(chunks.iter().all(|chunk| chunk.len() <= 4000));
        assert_eq!(chunks.concat(), line);
    }

    #[test]
    fn windows_candidates_prefer_powershell_and_cmd_is_the_last_fallback() {
        assert_eq!(
            ShellKind::candidates(Platform::Windows),
            [ShellKind::PowerShell, ShellKind::Pwsh, ShellKind::Cmd]
        );
        assert_eq!(ShellKind::candidates(Platform::Unix), [ShellKind::Bash, ShellKind::Zsh]);
        assert_eq!(platform(Some("D:/code/app")), Platform::Windows);
        assert_eq!(platform(Some("//server/share/app")), Platform::Windows);
        assert_eq!(platform(Some("/home/me/app")), Platform::Unix);
    }

    #[test]
    fn refusal_messages_name_the_shell_capability() {
        assert_eq!(
            named_capability(&Error::Denied("process:bash".into())).as_deref(),
            Some("process:bash")
        );
        assert_eq!(
            named_capability(&Error::Failed(
                "process:powershell: powershell was not found on PATH".into()
            ))
            .as_deref(),
            Some("process:powershell")
        );
        assert_eq!(named_capability(&Error::Failed("spawn failed".into())), None);
    }

    #[test]
    fn shell_capabilities_are_not_agent_capabilities() {
        for capability in [
            "process:bash",
            "process:zsh",
            "process:powershell",
            "process:pwsh",
            "process:cmd",
        ] {
            assert!(is_shell_capability(capability), "{capability}");
        }
        assert!(!is_shell_capability("process:claude"));
        assert!(!is_shell_capability("process:npm"));
        assert!(!is_shell_capability("project.read"));
    }
}
