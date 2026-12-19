//! Installing, updating and removing agent CLIs.
//!
//! Every supported agent has an npm package behind its launcher. A job is a
//! queue of steps run one at a time, polled on a timer and forwarded line by
//! line to the panel, so a slow registry never blocks a view event.

use crate::agents::AgentSpec;

/// A step that prints nothing for this many 300 ms ticks is treated as hung
/// and killed. `npm install -g` of a large tree can legitimately take minutes,
/// and without a TTY npm prints nothing until it is done (the progress bar is
/// TTY-only), so the window has to be generous: five minutes of complete
/// silence means the registry stopped answering, not that npm is busy.
pub const STEP_IDLE_TIMEOUT_TICKS: u32 = 1_000;

/// An absolute ceiling per step (20 min), so a program that prints endlessly
/// without finishing still ends. A version listing reads a few lines and
/// finishes long before this.
pub const STEP_MAX_TICKS: u32 = 4_000;

/// npm warns about its own configuration whenever `--allow-scripts` is passed,
/// and that warning is not a failure: the flag is precisely what the panel
/// wants there. Telling the user their install "failed" because npm mentioned
/// an ignored `.npmrc` entry is wrong, so the line is dropped from the job
/// stream and from a failure summary. It is still allowed to *accompany* a
/// real failure — the other lines are what get reported.
pub fn is_benign_warning(line: &str) -> bool {
    let lower = line.trim().to_ascii_lowercase();
    // `npm warn install-scripts .npmrc allow-scripts setting is being ignored
    // because --allow-scripts was passed on the command line`
    (lower.contains("npm warn") || lower.contains("npm notice"))
        && lower.contains("allow-scripts")
        && lower.contains("ignored")
}

/// One command of a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// Shown in the panel when the step starts.
    pub label: String,
    pub program: String,
    pub args: Vec<String>,
    /// A failed step that still lets the job continue (best-effort cleanup).
    pub best_effort: bool,
    /// Arguments to run instead when this step fails because the configured
    /// registry does not carry a package the install needs (a mirror that
    /// never synced a platform-native optional dependency). Set once: a
    /// retry that fails too is the step's final answer.
    pub registry_retry: Option<Vec<String>>,
    /// Arguments to run instead when npm reported blocked install scripts of
    /// the package's *dependencies* (dsh needs node-pty and koffi built) though
    /// the step itself exited 0. Set once.
    pub scripts_retry: Option<Vec<String>>,
}

/// One running install/update/uninstall job: a queue of steps, one child
/// process at a time.
pub struct InstallJob {
    pub id: String,
    pub agent: &'static str,
    /// `install`, `update`, `uninstall` or `versions`.
    pub kind: String,
    pub steps: Vec<Step>,
    pub index: usize,
    pub child: Option<openidea_plugin::host::Child>,
    /// stdout/stderr accumulated but not yet split into lines.
    pub pending: String,
    pub pending_err: String,
    pub stderr: String,
    pub lines: Vec<String>,
    pub exit: Option<i32>,
    /// The first step only lists release tags; the build steps are created
    /// from the version that listing produced.
    pub resolving: bool,
    /// The version chosen for the job (empty: the newest tag).
    pub version: String,
    /// This job already retried against the public npm registry, so a second
    /// registry-shaped failure is reported instead of retried again.
    pub public_registry: bool,
    /// Ticks the current step has gone without producing a byte. A step that
    /// stays silent past `STEP_TIMEOUT_TICKS` is killed and reported instead of
    /// leaving the panel with a spinner that never ends.
    pub idle_ticks: u32,
    /// Ticks the current step has been running, so a slow but chatty step
    /// (npm printing progress every second) is never cut off.
    pub total_ticks: u32,
    /// The npm global prefix that owns the installed launcher when it is not
    /// the default one (`nvm`/`fnm`/another Node version): npm runs with
    /// `--prefix=<this>` so the update or uninstall actually touches the
    /// package the probe found. Empty means the default npm prefix.
    pub npm_prefix: Option<String>,
}

impl InstallJob {
    pub fn new(
        id: String,
        agent: &'static str,
        kind: String,
        steps: Vec<Step>,
        resolving: bool,
        version: String,
    ) -> Self {
        Self {
            id,
            agent,
            kind,
            steps,
            index: 0,
            child: None,
            pending: String::new(),
            pending_err: String::new(),
            stderr: String::new(),
            lines: Vec::new(),
            exit: None,
            resolving,
            version,
            public_registry: false,
            idle_ticks: 0,
            total_ticks: 0,
            npm_prefix: None,
        }
    }
}

/// The npm package an agent's launcher comes from.
pub fn package(agent: &AgentSpec) -> Option<&'static str> {
    npm_package(agent.id)
}

/// Whether this plugin can install, update and remove the agent itself.
pub fn is_managed(agent: &AgentSpec) -> bool {
    package(agent).is_some()
}

fn npm_package(id: &str) -> Option<&'static str> {
    Some(match id {
        "dsh" => "@deepseek-ai/dsh",
        "claude" => "@anthropic-ai/claude-code",
        "codebuddy" => "@tencent-ai/codebuddy-code",
        "codex" => "@openai/codex",
        "opencode" => "opencode-ai",
        "pi" => "@earendil-works/pi-coding-agent",
        // The community ZCode terminal client (bin `zcode`). This is NOT the
        // official ZCode source build from github.com/zai-org/ZCode; it is the
        // unofficial npm package that packages the pinned Desktop runtime.
        "zcode" => "zcode-app-cli",
        _ => return None,
    })
}

/// The npm invocation for a job. `version` empty means the package's latest.
pub fn command(kind: &str, package: &str, version: &str) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    match kind {
        "uninstall" => {
            args.extend(["uninstall".into(), "-g".into(), package.into()]);
        }
        "versions" => {
            args.extend([
                "view".into(),
                package.into(),
                "versions".into(),
                "--json".into(),
            ]);
        }
        // install / update both install a version; update pins latest.
        _ => {
            let target = if version.is_empty() {
                package.to_owned()
            } else {
                format!("{package}@{version}")
            };
            args.extend(["install".into(), "-g".into(), target]);
            // npm 11+ refuses install-time lifecycle scripts unless the package
            // is named in its `allow-scripts` policy. Several agent packages
            // need theirs: claude-code's postinstall copies the platform-native
            // binary over its stub, and dsh runs installers of its own. Without
            // this the install "succeeds" into an unusable launcher, so the one
            // package being installed is approved here.
            args.push(format!("--allow-scripts={package}"));
        }
    }
    args
}

/// The same install run against the public npm registry. Used when the
/// configured registry answers 404 for a package the install depends on: a
/// mirror in front of npm can lag behind or never sync a platform-native
/// optional dependency (`@anthropic-ai/claude-code-win32-x64` is a real case),
/// and the package itself is fine upstream.
pub fn public_registry_command(kind: &str, package: &str, version: &str) -> Vec<String> {
    let mut args = command(kind, package, version);
    args.push("--registry=https://registry.npmjs.org".into());
    args
}

/// Whether a failed install's stderr is the registry missing a package (rather
/// than a bad version, a permission problem, or a build failure).
pub fn registry_missing_package(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    // npm's E404 block: "npm error 404 No match found for version …" and
    // "404 Not Found - GET https://registry…". A missing optional dependency
    // prints the same 404 for the dependency's name.
    lower.contains("e404")
        || lower.contains("404 not found")
        || lower.contains("no match found for version")
        || lower.contains("could not be found or you do not have permission")
}

/// The packages whose install scripts npm reported as blocked, from its
/// `install-scripts` warning block:
///
/// ```text
/// npm warn install-scripts   node-pty@1.2.0-beta.15 (install: …)
/// npm warn install-scripts Run `npm install -g --allow-scripts=a,b,c` …
/// ```
///
/// Only the package names are taken (not versions): the panel's own entry and
/// the user's existing `.npmrc` allowlist are merged with them, because passing
/// `--allow-scripts` on the command line *replaces* every other source — that
/// is how a dsh install ends up with node-pty and koffi scripts blocked while
/// the user's own allowlist listed them.
pub fn blocked_script_packages(stderr: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut in_block = false;
    for line in stderr.lines() {
        let Some(rest) = line.split("install-scripts").nth(1) else { continue };
        let text = rest.trim();
        // The block starts with an "N packages had install scripts blocked"
        // line and ends with the "Run `npm install -g --allow-scripts=…`" hint.
        if text.contains("had install scripts blocked") {
            in_block = true;
            continue;
        }
        if text.starts_with("Run `npm install") || text.starts_with("npm config set") {
            in_block = false;
            continue;
        }
        if !in_block {
            continue;
        }
        // "pkg@1.2.3 (postinstall: …)" → "pkg"; a scoped name keeps its scope.
        let Some(before_paren) = text.split(' ').next() else { continue };
        let name = before_paren.rsplit_once('@').map(|(n, _)| n).unwrap_or(before_paren);
        let name = name.trim();
        if name.is_empty() || names.iter().any(|seen| seen == name) {
            continue;
        }
        names.push(name.to_owned());
    }
    names
}

/// The package names the user's npm configuration already allows to run
/// install scripts. Passing `--allow-scripts` on the command line overrides
/// that setting wholesale, so the panel merges it back in: an install must not
/// quietly stop running scripts the user had already approved.
pub fn configured_allow_scripts(platform: crate::shell::Platform) -> Vec<String> {
    let out = match crate::shell::run_process(
        platform,
        "npm",
        &["config".into(), "get".into(), "allow-scripts".into()],
        None,
    ) {
        Ok(output) if output.status == Some(0) => output.stdout,
        _ => return Vec::new(),
    };
    let text = out.trim();
    // `undefined` when unset; a space- or comma-separated list otherwise.
    if text.is_empty() || text.eq_ignore_ascii_case("undefined") {
        return Vec::new();
    }
    text.split([',', ' ', '\n', '\t'])
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The install arguments with extra packages added to `--allow-scripts`.
/// `extra` is the union of what the package needs and what is already allowed
/// in the user's npm configuration, so nothing that used to run stops running.
pub fn allow_scripts_command(
    kind: &str,
    package: &str,
    version: &str,
    extra: &[String],
    registry: Option<&str>,
) -> Vec<String> {
    let mut names: Vec<String> = vec![package.to_owned()];
    for name in extra {
        if !names.iter().any(|seen| seen == name) {
            names.push(name.clone());
        }
    }
    let mut args = command(kind, package, version);
    // `command` added the single-package entry; replace it with the union.
    args.retain(|arg| !arg.starts_with("--allow-scripts="));
    args.push(format!("--allow-scripts={}", names.join(",")));
    if let Some(registry) = registry {
        args.push(format!("--registry={registry}"));
    }
    args
}

/// The steps behind an npm agent's job. A downgrade removes the installed
/// package first, then installs the requested version; the uninstall is
/// best-effort because the CLI may have come from a vendor installer.
pub fn npm_steps(kind: &str, package: &str, version: &str) -> Vec<Step> {
    if kind == "downgrade" {
        let mut remove = npm_step("uninstall", package, "");
        remove.label = "Removing the installed version…".into();
        remove.best_effort = true;
        let mut install = npm_step("install", package, version);
        install.label = "Installing the requested version…".into();
        return vec![remove, install];
    }
    vec![npm_step(kind, package, version)]
}

/// The single step behind an npm agent's job.
pub fn npm_step(kind: &str, package: &str, version: &str) -> Step {
    let label = match kind {
        "uninstall" => "Removing the npm package…",
        "versions" => "Listing published versions…",
        _ => "Installing the npm package…",
    };
    let mut step = Step {
        label: label.into(),
        program: "npm".into(),
        args: command(kind, package, version),
        best_effort: false,
        registry_retry: None,
        scripts_retry: None,
    };
    // Only an install can fail on a registry that lacks a package, or warn that
    // dependency scripts were blocked; a version listing or an uninstall has
    // nothing to retry. The scripts retry is filled in from npm's own warning
    // once the step runs, since only it knows which dependencies need builds.
    if !matches!(kind, "uninstall" | "versions") {
        step.registry_retry = Some(public_registry_command(kind, package, version));
    }
    step
}

/// The OS and CPU tokens npm appends to a platform-specific build. A package
/// such as `@openai/codex` publishes one build per platform beside the plain
/// release (`0.177.1-win32-x64`, `0.178.0-alpha.3-darwin-arm64`, …), and only
/// the plain release resolves to the build this machine needs — npm picks it
/// from the package's `optionalDependencies`. Listing the other platforms'
/// builds offered versions that would install the wrong binary or fail.
const PLATFORM_OS: &[&str] = &["win32", "darwin", "linux", "freebsd", "openbsd", "android"];
const PLATFORM_ARCH: &[&str] = &[
    "x64", "arm64", "ia32", "arm", "universal", "ppc64", "s390x", "riscv64",
];

/// Whether a version is a build for one specific platform, e.g.
/// `0.177.1-win32-x64`. The suffix has to end in `<os>-<arch>`, so a
/// prerelease whose tail merely looks like a hash (`2.10.0-canary.…-25a619c`)
/// stays a normal release.
pub fn is_platform_variant(version: &str) -> bool {
    let mut tail = version.rsplit('-');
    let (Some(arch), Some(os)) = (tail.next(), tail.next()) else {
        return false;
    };
    PLATFORM_OS.contains(&os) && PLATFORM_ARCH.contains(&arch)
}

/// A published-version list without the per-platform builds. When a package
/// exists *only* as platform builds the original list is kept, so the picker
/// never becomes empty.
pub fn without_platform_variants(versions: Vec<String>) -> Vec<String> {
    let filtered: Vec<String> = versions
        .iter()
        .filter(|version| !is_platform_variant(version))
        .cloned()
        .collect();
    if filtered.is_empty() { versions } else { filtered }
}

/// Version strings from `npm view <pkg> versions --json`, newest first.
/// Anything that is not a version is dropped, so a notice printed by npm
/// never becomes a choice. A prerelease (`0.2.3-alpha.4`) sorts below every
/// stable release, so a canary published after the latest release is never
/// presented as the obvious pick. Per-platform builds are dropped (see
/// `is_platform_variant`).
pub fn parse_versions(stdout: &str) -> Vec<String> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(stdout.trim()) else {
        // A package with a single published version prints a bare string.
        let single = stdout.trim().trim_matches('"');
        return if looks_like_version(single) {
            vec![single.to_owned()]
        } else {
            Vec::new()
        };
    };
    let versions: Vec<String> = match value {
        serde_json::Value::Array(items) => items
            .into_iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .filter(|text| looks_like_version(text))
            .collect(),
        serde_json::Value::String(one) if looks_like_version(&one) => vec![one],
        _ => Vec::new(),
    };
    sort_versions(without_platform_variants(versions))
}

/// Sorts newest first, keeping stable releases ahead of prereleases.
fn sort_versions(mut versions: Vec<String>) -> Vec<String> {
    use std::cmp::Ordering;
    versions.sort_by(|a, b| match (is_prerelease(a), is_prerelease(b)) {
        (false, true) => Ordering::Less,
        (true, false) => Ordering::Greater,
        _ => compare_versions(b, a),
    });
    versions.dedup();
    versions
}

fn is_prerelease(text: &str) -> bool {
    // Build metadata follows '+' and never affects precedence, even when it
    // contains a hyphen.
    text.split('+')
        .next()
        .unwrap_or(text)
        .contains('-')
}

/// Whether a version string is safe to put after `package@` on npm's argv.
/// Accepts semver versions and dist-tags (alphanumeric, `.`, `-`, `+`, `_`)
/// while rejecting npm aliases (`npm:`), git/file/url specs and whitespace.
pub fn is_safe_version(version: &str) -> bool {
    let version = version.trim();
    !version.is_empty()
        && version.len() <= 64
        && version.starts_with(|c: char| c.is_ascii_alphanumeric())
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'))
}

/// The one line worth showing from a failed step's stderr. npm prints an
/// E404 as a block of `npm error` lines; keeping the first meaningful line
/// (and dropping the log-file and tarball boilerplate) turns a wall of text
/// into a sentence the panel can show.
pub fn summarize_error(stderr: &str) -> String {
    let mut picked: Vec<String> = Vec::new();
    for line in stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        let text = line.strip_prefix("npm error ").unwrap_or(line).trim();
        // npm prefixes its E404 block with the status code on every line:
        // "npm error 404 Not Found - GET …".
        let text = text.strip_prefix("404 ").map(str::trim).unwrap_or(text);
        // Its own "the .npmrc allow-scripts setting is ignored" notice explains
        // a flag the panel passes on purpose; it is not why the step failed.
        if is_benign_warning(text) {
            continue;
        }
        let lower = text.to_ascii_lowercase();
        if lower == "404"
            || lower.starts_with("code ")
            || lower.starts_with("a complete log")
            || lower.starts_with("note that you can also install")
            || lower.starts_with("this is not a bug")
        {
            continue;
        }
        if text.starts_with("npm error") {
            continue;
        }
        if picked.iter().any(|seen| seen == text) {
            continue;
        }
        picked.push(text.to_owned());
        if picked.len() == 2 {
            break;
        }
    }
    let summary = if picked.is_empty() {
        stderr
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .unwrap_or("")
            .to_owned()
    } else {
        picked.join(" — ")
    };
    let summary = summary.trim();
    if summary.chars().count() > 400 {
        let mut cut = summary
            .char_indices()
            .nth(400)
            .map(|(index, _)| index)
            .unwrap_or(summary.len());
        while !summary.is_char_boundary(cut) {
            cut += 1;
        }
        format!("{}…", &summary[..cut])
    } else {
        summary.to_owned()
    }
}

/// Semver-ish: two or three dot-separated numeric parts, optional suffix.
fn looks_like_version(text: &str) -> bool {
    if !is_safe_version(text) {
        return false;
    }
    let mut pieces = text.splitn(2, ['-', '+']);
    let core = pieces.next().unwrap_or("");
    let suffix = pieces.next().unwrap_or("");
    if !suffix.is_empty()
        && !suffix
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
    {
        return false;
    }
    let parts: Vec<&str> = core.split('.').collect();
    (2..=3).contains(&parts.len())
        && parts
            .iter()
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
}

/// The first version token in a CLI's output, keeping a prerelease suffix
/// (`"4.0.0 (CLI 0.18.1)"` → `"4.0.0"`, `"dsh 0.2.2-rc.5"` → `"0.2.2-rc.5"`).
pub fn version_core(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let start = bytes.iter().position(u8::is_ascii_digit)?;
    let mut end = start;
    while end < bytes.len() {
        let byte = bytes[end];
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+') {
            end += 1;
        } else {
            break;
        }
    }
    let token = text[start..end].trim_matches(|c: char| c == '.' || c == '-' || c == '+');
    let core = token.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    if (2..=3).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    {
        Some(token.to_owned())
    } else {
        None
    }
}

/// Compares two prerelease suffixes the way semver does: dot-separated
/// identifiers, numeric ones compared numerically and below non-numeric ones,
/// with a shorter list below a longer one that shares its prefix.
fn compare_prerelease(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut left = a.split('.');
    let mut right = b.split('.');
    loop {
        match (left.next(), right.next()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(l), Some(r)) => {
                let order = match (l.parse::<u128>(), r.parse::<u128>()) {
                    (Ok(ln), Ok(rn)) => ln.cmp(&rn),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    (Err(_), Err(_)) => l.cmp(r),
                };
                if order != Ordering::Equal {
                    return order;
                }
            }
        }
    }
}

/// Compares versions the way npm orders releases: numeric core first, then a
/// prerelease suffix (`0.2.2-rc.4` < `0.2.2-rc.9` < `0.2.2-rc.10` < `0.2.2`);
/// build metadata after '+' is ignored.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let split = |text: &str| {
        let without_build = text.split('+').next().unwrap_or(text);
        let (core_text, suffix) = match without_build.split_once('-') {
            Some((core, suffix)) => (core, suffix.to_owned()),
            None => (without_build, String::new()),
        };
        let core: Vec<u64> = core_text
            .split('.')
            .filter_map(|part| part.parse().ok())
            .collect();
        (core, suffix)
    };
    let (left, left_suffix) = split(a);
    let (right, right_suffix) = split(b);
    for i in 0..left.len().max(right.len()) {
        let l = left.get(i).copied().unwrap_or(0);
        let r = right.get(i).copied().unwrap_or(0);
        match l.cmp(&r) {
            Ordering::Equal => continue,
            other => return other,
        }
    }
    match (left_suffix.is_empty(), right_suffix.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => compare_prerelease(&left_suffix, &right_suffix),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_downgrade_uninstalls_then_installs_the_requested_version() {
        let steps = npm_steps("downgrade", "@openai/codex", "0.50.1");
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].args, ["uninstall", "-g", "@openai/codex"]);
        assert!(steps[0].best_effort);
        assert_eq!(
            steps[1].args[..3],
            ["install", "-g", "@openai/codex@0.50.1"]
        );
        assert!(!steps[1].best_effort);
    }

    #[test]
    fn an_install_allows_the_packages_own_lifecycle_scripts() {
        // npm 11+ blocks postinstall unless the package is named, and claude
        // code's postinstall is what installs its native binary.
        let step = npm_step("install", "@anthropic-ai/claude-code", "2.1.341");
        assert_eq!(
            step.args[..3],
            ["install", "-g", "@anthropic-ai/claude-code@2.1.341"]
        );
        assert!(
            step.args
                .contains(&"--allow-scripts=@anthropic-ai/claude-code".to_string())
        );
        // Listing and uninstalling have no scripts to allow.
        assert!(
            !npm_step("uninstall", "opencode-ai", "")
                .args
                .iter()
                .any(|a| a.starts_with("--allow"))
        );
        assert!(
            !npm_step("versions", "opencode-ai", "")
                .args
                .iter()
                .any(|a| a.starts_with("--allow"))
        );
    }

    #[test]
    fn only_an_install_retries_against_the_public_registry() {
        let step = npm_step("install", "@anthropic-ai/claude-code", "2.1.341");
        let retry = step.registry_retry.expect("an install retries upstream");
        assert!(retry.contains(&"--registry=https://registry.npmjs.org".to_string()));
        assert!(retry.contains(&"--allow-scripts=@anthropic-ai/claude-code".to_string()));
        assert!(
            npm_step("uninstall", "opencode-ai", "")
                .registry_retry
                .is_none()
        );
        assert!(
            npm_step("versions", "opencode-ai", "")
                .registry_retry
                .is_none()
        );
    }

    #[test]
    fn a_registry_404_is_told_apart_from_other_failures() {
        assert!(registry_missing_package(
            "npm error code E404\nnpm error 404 No match found for version 2.1.341"
        ));
        assert!(registry_missing_package(
            "npm error 404 Not Found - GET https://registry.npmmirror.com/@x/y - Not found"
        ));
        assert!(!registry_missing_package(
            "npm error EACCES: permission denied"
        ));
        assert!(!registry_missing_package(""));
    }

    #[test]
    fn blocked_dependency_scripts_are_named_from_npms_warning() {
        // The real block npm prints for a dsh install whose dependencies were
        // not cleared: the package itself built, node-pty and friends did not.
        let stderr = "npm warn install-scripts 4 packages had install scripts blocked because they are not covered by allowScripts:\n\
                      npm warn install-scripts   @deepseek-ai/dsh-subprocess-local@0.2.3-alpha.4 (postinstall: node scripts/ensure-spawn-helper.mjs)\n\
                      npm warn install-scripts   koffi@3.1.1 (install: node ./cnoke.cjs -P . -D src/koffi --prebuild --release)\n\
                      npm warn install-scripts   node-pty@1.2.0-beta.15 (install: node scripts/prebuild.js || node-gyp rebuild)\n\
                      npm warn install-scripts   protobufjs@7.6.6 (postinstall: node scripts/postinstall)\n\
                      npm warn install-scripts Run `npm install -g --allow-scripts=a,b` to allow these scripts once";
        assert_eq!(
            blocked_script_packages(stderr),
            ["@deepseek-ai/dsh-subprocess-local", "koffi", "node-pty", "protobufjs"]
        );
        assert!(blocked_script_packages("npm warn deprecated node-domexception@1.0.0: …").is_empty());
        assert!(blocked_script_packages("").is_empty());
    }

    #[test]
    fn a_scripts_retry_names_the_package_and_the_blocked_dependencies() {
        let extra = ["node-pty".to_string(), "koffi".to_string()];
        let args = allow_scripts_command("install", "@deepseek-ai/dsh", "0.2.3-alpha.4", &extra, None);
        let entry = args
            .iter()
            .find(|a| a.starts_with("--allow-scripts="))
            .expect("an allow-scripts entry");
        // The package comes first, then the dependencies; one entry, no repeats.
        assert_eq!(entry, "--allow-scripts=@deepseek-ai/dsh,node-pty,koffi");
        assert_eq!(args.iter().filter(|a| a.starts_with("--allow-scripts=")).count(), 1);
        // A duplicate of the package itself is not added twice.
        let dup = allow_scripts_command("install", "@deepseek-ai/dsh", "", &["@deepseek-ai/dsh".to_string()], None);
        assert_eq!(
            dup.iter().find(|a| a.starts_with("--allow-scripts=")).unwrap(),
            "--allow-scripts=@deepseek-ai/dsh"
        );
        // The registry flag rides along when the retry is the upstream one.
        let upstream = allow_scripts_command("install", "p", "", &[], Some("https://registry.npmjs.org"));
        assert!(upstream.contains(&"--registry=https://registry.npmjs.org".to_string()));
    }

    #[test]
    fn version_cores_are_read_out_of_cli_banners() {
        assert_eq!(version_core("4.0.0 (CLI 0.18.1)").as_deref(), Some("4.0.0"));
        assert_eq!(version_core("claude 1.0.60").as_deref(), Some("1.0.60"));
        assert_eq!(
            version_core("dsh 0.2.2-rc.5").as_deref(),
            Some("0.2.2-rc.5")
        );
        assert_eq!(version_core("no version here"), None);
        assert!(compare_versions("1.2.10", "1.2.9").is_gt());
        assert!(compare_versions("0.50.0", "0.50.1").is_lt());
        assert!(compare_versions("1.0", "1.0.0").is_eq());
        // A prerelease sorts below its release and above the previous rc.
        assert!(compare_versions("0.2.2-rc.4", "0.2.2-rc.5").is_lt());
        assert!(compare_versions("0.2.2-rc.5", "0.2.2").is_lt());
    }

    #[test]
    fn install_pins_a_version_and_update_asks_for_latest() {
        assert_eq!(
            command("install", "@openai/codex", "0.50.1"),
            [
                "install",
                "-g",
                "@openai/codex@0.50.1",
                "--allow-scripts=@openai/codex"
            ]
        );
        assert_eq!(
            command("install", "@openai/codex", ""),
            [
                "install",
                "-g",
                "@openai/codex",
                "--allow-scripts=@openai/codex"
            ]
        );
        assert_eq!(
            command("update", "@openai/codex", ""),
            [
                "install",
                "-g",
                "@openai/codex",
                "--allow-scripts=@openai/codex"
            ]
        );
        assert_eq!(
            command("uninstall", "@openai/codex", ""),
            ["uninstall", "-g", "@openai/codex"]
        );
    }

    #[test]
    fn version_list_is_newest_first_and_accepts_a_single_version() {
        assert_eq!(
            parse_versions(r#"["0.1.0","0.2.0","0.3.0"]"#),
            ["0.3.0", "0.2.0", "0.1.0"]
        );
        assert_eq!(parse_versions(r#""1.2.3""#), ["1.2.3"]);
        assert!(parse_versions("").is_empty());
        assert!(parse_versions("not json").is_empty());
    }

    #[test]
    fn per_platform_builds_are_dropped_from_the_version_list() {
        // `@openai/codex` publishes one build per platform beside the release.
        let stdout = r#"["0.177.0-alpha.7-linux-arm64","0.177.0-alpha.7-win32-x64","0.177.0","0.177.1-darwin-x64","0.177.1-win32-arm64","0.177.1"]"#;
        assert_eq!(parse_versions(stdout), ["0.177.1", "0.177.0"]);
        assert!(is_platform_variant("0.178.0-alpha.3-darwin-arm64"));
        assert!(is_platform_variant("0.177.1-win32-x64"));
        assert!(!is_platform_variant("0.177.1"));
        // A canary's random tail is not an OS/arch pair.
        assert!(!is_platform_variant("2.10.0-canary.20261207020301-c2dcfe7"));
        assert!(!is_platform_variant("3.0.0-canary.20261109125038"));
    }

    #[test]
    fn a_package_published_only_as_platform_builds_keeps_its_list() {
        let versions = vec!["1.0.0-win32-x64".to_owned(), "1.0.0-win32-arm64".to_owned()];
        assert_eq!(without_platform_variants(versions.clone()), versions);
    }

    #[test]
    fn a_canary_published_after_the_latest_release_does_not_lead_the_list() {
        let stdout = r#"["2.9.0","2.9.1","2.10.0-canary.20261207020301-c2dcfe7","3.0.0-canary.20261109125038"]"#;
        let versions = parse_versions(stdout);
        // Stable releases first, newest first; canaries below them.
        assert_eq!(&versions[..2], ["2.9.1", "2.9.0"]);
        assert_eq!(versions[2], "3.0.0-canary.20261109125038");
        assert_eq!(versions[3], "2.10.0-canary.20261207020301-c2dcfe7");
        // A package with only prereleases still lists them, newest first.
        let rc = parse_versions(r#"["0.2.1-rc.1","0.2.2-rc.4","0.2.2-rc.5","0.2.3-alpha.1"]"#);
        assert_eq!(rc[0], "0.2.3-alpha.1");
        assert_eq!(rc.last().unwrap(), "0.2.1-rc.1");
    }

    #[test]
    fn an_npm_404_becomes_one_readable_line() {
        let stderr = "npm error code E404\n\
                      npm error 404 Not Found - GET https://registry.npmjs.org/@moonshot-ai%2fkimi-cli - Not found\n\
                      npm error 404\n\
                      npm error 404  The requested resource '@moonshot-ai/kimi-cli@*' could not be found or you do not have permission to access it.\n\
                      npm error 404\n\
                      npm error 404 Note that you can also install from a\n\
                      npm error 404 tarball, folder, http url, or git url.\n\
                      npm error A complete log of this run can be found in: C:\\npm-cache\\_logs\\x.log";
        let summary = summarize_error(stderr);
        assert_eq!(
            summary,
            "Not Found - GET https://registry.npmjs.org/@moonshot-ai%2fkimi-cli - Not found — The requested resource '@moonshot-ai/kimi-cli@*' could not be found or you do not have permission to access it."
        );
        assert!(!summary.contains("A complete log"));
        assert!(!summary.contains("tarball"));
        assert_eq!(summarize_error(""), "");
    }

    #[test]
    fn every_supported_agent_has_an_npm_package() {
        for agent in crate::agents::AGENTS {
            assert!(
                package(agent).is_some(),
                "{} needs an npm package",
                agent.id
            );
            assert!(is_managed(agent));
        }
    }

    #[test]
    fn npms_own_allow_scripts_notice_is_not_a_warning_to_show() {
        // Passing `--allow-scripts` makes npm complain that it is ignoring the
        // same setting in `.npmrc`. That is the flag doing its job, not a
        // problem with the install, so it never reaches the panel.
        assert!(is_benign_warning(
            "npm warn install-scripts .npmrc allow-scripts setting is being ignored because --allow-scripts was passed on the command line"
        ));
        // Real warnings stay.
        assert!(!is_benign_warning(
            "npm warn deprecated node-domexception@1.0.0: Use your platform's native DOMException instead"
        ));
        assert!(!is_benign_warning(
            "npm warn install-scripts 4 packages had install scripts blocked because they are not covered by allowScripts:"
        ));
        assert!(!is_benign_warning(
            "npm error 404 Not Found - GET https://registry.npmjs.org/missing"
        ));
    }

    #[test]
    fn a_failure_summary_does_not_lead_with_the_benign_notice() {
        let stderr = "npm warn install-scripts .npmrc allow-scripts setting is being ignored because --allow-scripts was passed on the command line\n\
                      npm error 404 Not Found - GET https://registry.npmjs.org/nope\n\
                      npm error This package does not exist.";
        let summary = summarize_error(stderr);
        assert!(!summary.contains("being ignored"), "{summary}");
        assert!(summary.contains("Not Found"), "{summary}");
        assert!(summary.contains("does not exist"), "{summary}");
    }

    #[test]
    fn semver_prerelease_numbers_compare_numerically_and_ignore_build_metadata() {
        assert!(compare_versions("0.2.2-rc.10", "0.2.2-rc.9").is_gt());
        assert!(compare_versions("0.2.2-rc.9", "0.2.2-rc.10").is_lt());
        assert!(compare_versions("1.0.0+build-1", "1.0.0+build-2").is_eq());
        assert!(!is_prerelease("1.0.0+build-1"));
        assert_eq!(version_core("127.0.0.1"), None);
        assert_eq!(version_core("1.2.3.4"), None);
    }

    #[test]
    fn version_selection_rejects_npm_aliases_and_flags() {
        assert!(is_safe_version("0.2.2-rc.5"));
        assert!(is_safe_version("latest"));
        assert!(!is_safe_version("npm:evil-pkg"));
        assert!(!is_safe_version("file:../x"));
        assert!(!is_safe_version("--registry=https://evil"));
        assert!(!is_safe_version("1.0.0; rm -rf /"));
        assert_eq!(parse_versions(r#"["1.0.0","npm:evil"]"#), ["1.0.0"]);
    }
}
