//! Local agent-CLI adapter: runs `claude -p`, `cursor-agent -p`, `opencode run`, `codex exec`, `copilot -p` or `agy -p` as a completion backend.
//!
//! `yogurt-server` reaches this only when the active `providers` row is explicitly `adapter: "cli"`.
//! There is deliberately no automatic fallback from an unreachable HTTP provider to this,
//! because silently rerouting a meeting's content to a different backend is a change the user must opt into.
//!
//! `claude` (`--output-format stream-json --verbose --include-partial-messages`) and `agy` (`--output-format stream-json`) stream incremental NDJSON,
//! `opencode run --format json`, `codex exec --json` and `copilot --output-format json` print JSON lines,
//! and `cursor-agent` prints one JSON object with `result` and `is_error`, so [`LineParser`] dispatches on the program.

use crate::{ChatChunk, ChatMessage, ChatRequest, ChatResponse, LlmClient, Usage};
use anyhow::{anyhow, bail, Context, Result};
use async_trait::async_trait;
use futures_util::stream::{self, BoxStream, StreamExt};
use serde::Deserialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::task::JoinHandle;

/// Hard ceiling on one CLI subprocess, so a wedged process (auth prompt with no TTY, a huge transcript) cannot hang the handler.
/// Sized off `GENERATION_TIMEOUT` because it bounds a whole generation.
/// `response_timeout` is what the caller waits; this is the inner guard.
const CLI_TIMEOUT: Duration = crate::GENERATION_TIMEOUT;

/// Cap on stderr retained for error diagnostics so a chatty CLI cannot fill memory or block on a full pipe.
const MAX_STDERR_BYTES: usize = 64 * 1024;

/// Grace window for a CLI process that already emitted its terminal JSON result to exit cleanly on its own before `kill_on_drop`.
const TEARDOWN_GRACE: Duration = Duration::from_secs(2);

/// Grace window for the stdin writer task to settle after a terminal JSON event arrives.
/// Normal runs have already read stdin to EOF before answering; this only covers a tiny prompt
/// still flushing into the kernel pipe buffer, and rejects a child that answered without
/// consuming the prompt.
const STDIN_FINISH_GRACE: Duration = Duration::from_millis(250);

/// Replaces Claude Code's ~11k-token coding-agent system prompt on extraction calls.
/// Constant across calls so prompt caching hits the system prefix on every enhance, chat, and recap.
const CLAUDE_SYSTEM_PROMPT: &str = "Follow the instructions in the prompt accurately. Answer directly with the requested output and no extra commentary.";

/// Disables persistent extended thinking on extraction calls; pairs with `--effort low` and the thinking env vars.
const CLAUDE_SETTINGS: &str = r#"{"alwaysThinkingEnabled":false}"#;

const CLAUDE_ENV: &[(&str, &str)] = &[
    ("DISABLE_AUTOUPDATER", "1"),
    ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1"),
    ("DISABLE_TELEMETRY", "1"),
    ("DISABLE_ERROR_REPORTING", "1"),
    ("MAX_THINKING_TOKENS", "0"),
    ("CLAUDE_CODE_DISABLE_ADAPTIVE_THINKING", "1"),
];

/// Hard ceiling on a [`list_models`] probe: one catalog fetch with a user watching the Refresh button.
const LIST_MODELS_TIMEOUT: Duration = Duration::from_secs(30);

/// `codex features list` names that give the model a tool. Each goes to `--disable`.
const CODEX_DISABLED_FEATURES: &[&str] = &[
    "code_mode_host",
    "shell_tool",
    "unified_exec",
    "unified_exec_tty",
    "multi_agent",
    "apps",
    "plugins",
    "remote_plugin",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "in_app_browser",
    "computer_use",
    "image_generation",
    "view_image",
    "hooks",
    "skill_search",
    "skill_mcp_dependency_install",
    "tool_call_mcp_elicitation",
    "tool_suggest",
    "goals",
    "sleep_tool",
];

/// `COPILOT_ALLOW_ALL` auto-approves every tool and trusts the cwd's hooks and MCP servers.
/// `COPILOT_PROVIDER_BASE_URL` sends the prompt to a BYOK endpoint instead of the GitHub Copilot the user picked in Settings.
const COPILOT_STRIPPED_ENV: &[&str] = &["COPILOT_ALLOW_ALL", "COPILOT_PROVIDER_BASE_URL"];

/// The custom agent `agy` runs as, picked up from the scratch cwd's `.agents/agents/`.
/// `excludeDefaultComponents` with empty lists drops every built-in tool but `manage_task` (its own background tasks), the user's skills, rules and subagents, and the MCP servers.
const AGY_AGENT_NAME: &str = "yogurt-text-only";
const AGY_AGENT_FILE: &str = "---
name: yogurt-text-only
description: Text-only completion for yogurt.
mainAgent: true
excludeDefaultComponents: true
inheritMcp: false
tools: []
skills: []
rules: []
agents: []
---
# System Prompt
Answer the request in plain text. You have no tools.
";

/// Defense in depth under [`AGY_AGENT_FILE`]: the user's `settings.json` can set `toolPermission` to `always-proceed`, and these deny rules hold even if a release hands the agent a tool back.
const AGY_SETTINGS: &str = r#"{"toolPermission":"strict","permissions":{"deny":["command(*)","read_file(*)","write_file(*)","read_url(*)","execute_url(*)","download_url(*)","mcp(*)"]}}"#;

/// Which agent CLI backs a [`CliClient`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CliProgram {
    Claude,
    CursorAgent,
    OpenCode,
    Codex,
    Copilot,
    Agy,
}

impl CliProgram {
    /// Every variant, in preset order. The single place the set is enumerated.
    pub const ALL: &'static [CliProgram] = &[
        CliProgram::Claude,
        CliProgram::CursorAgent,
        CliProgram::OpenCode,
        CliProgram::Codex,
        CliProgram::Copilot,
        CliProgram::Agy,
    ];

    pub fn binary_name(self) -> &'static str {
        match self {
            CliProgram::Claude => "claude",
            CliProgram::CursorAgent => "cursor-agent",
            CliProgram::OpenCode => "opencode",
            CliProgram::Codex => "codex",
            CliProgram::Copilot => "copilot",
            CliProgram::Agy => "agy",
        }
    }

    /// Parse the id a `providers.model` row stores for a `cli`-adapter provider.
    pub fn parse(id: &str) -> Option<Self> {
        CliProgram::ALL
            .iter()
            .copied()
            .find(|p| p.binary_name() == id)
    }

    /// The arguments that make this CLI print its `--model` catalog and exit, or `None` if it has no such mode.
    ///
    /// `claude` has none: its four aliases ship as static preset suggestions.
    /// `copilot` has none either: its catalog only appears in a debug log, and its ACP `session/new` returns no model list.
    /// The others have ids that vary by account and plan.
    /// `codex debug models` is a debug command, so a Codex release may change or drop it.
    pub fn list_models_args(self) -> Option<&'static [&'static str]> {
        match self {
            CliProgram::Claude | CliProgram::Copilot => None,
            CliProgram::CursorAgent => Some(&["--list-models"]),
            CliProgram::OpenCode | CliProgram::Agy => Some(&["models"]),
            // `exec` ignores the user's config, so the catalog is pinned to the same default provider it uses.
            CliProgram::Codex => Some(&["debug", "models", "-c", r#"model_provider="openai""#]),
        }
    }
}

/// Ask `program` for the model ids its `--model` flag accepts.
///
/// A successful listing does not mean the models are usable.
/// The catalog is not plan-filtered: a free-tier cursor account lists 200+ ids and rejects every named one at call time.
/// `opencode models` lists models of providers with no credit left.
/// `test_provider`'s real completion is the only entitlement signal.
pub async fn list_models(program: CliProgram) -> Result<Vec<String>> {
    let args = program
        .list_models_args()
        .ok_or_else(|| anyhow!("{} has no model-list command", program.binary_name()))?;
    let flag = args.join(" ");
    let binary = find_on_path(program.binary_name())
        .ok_or_else(|| anyhow!("{} not found on $PATH", program.binary_name()))?;

    let mut cmd = tokio::process::Command::new(&binary);
    cmd.kill_on_drop(true)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());

    let output = tokio::time::timeout(LIST_MODELS_TIMEOUT, cmd.output())
        .await
        .map_err(|_| {
            anyhow!(
                "{} {flag} timed out after {}s",
                program.binary_name(),
                LIST_MODELS_TIMEOUT.as_secs()
            )
        })?
        .with_context(|| format!("failed to spawn {} CLI", program.binary_name()))?;

    if !output.status.success() {
        // This flag has no structured output to parse an error from, so stderr is all there is (a not-logged-in CLI lands here).
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        bail!(
            "{} {flag} failed{}",
            program.binary_name(),
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        );
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let models = match program {
        CliProgram::Codex => parse_codex_catalog(&stdout)?,
        _ => parse_model_list(&stdout),
    };
    if models.is_empty() {
        bail!("{} {flag} returned no models", program.binary_name());
    }
    Ok(models)
}

/// Pull model ids out of a plain-text catalog listing's stdout. Neither CLI offers JSON for it, and they print different lines:
///
/// - `cursor-agent --list-models`: an `Available models` header, a blank line, then `<id> - <human label>` per line.
/// - `opencode models`: a bare `<provider>/<model>` per line.
/// - `agy models`: `<id>\t<human label>` per line.
///
/// A tab, else a ` - `, marks the end of the id when present. The tab goes first because an agy label may hold a ` - `.
/// The whitespace filter drops cursor's header and any prose footer without knowing which format produced the line.
fn parse_model_list(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(
            |line| match line.split_once('\t').or_else(|| line.split_once(" - ")) {
                Some((id, _label)) => id.trim(),
                None => line.trim(),
            },
        )
        .filter(|id| !id.is_empty() && !id.contains(char::is_whitespace))
        .map(str::to_string)
        .collect()
}

#[derive(Deserialize)]
struct CodexCatalog {
    models: Vec<CodexModel>,
}

#[derive(Deserialize)]
struct CodexModel {
    slug: String,
    #[serde(default)]
    visibility: String,
}

/// `codex debug models` prints `{"models":[{"slug":..,"visibility":"list"|"hide",..}]}`.
/// Only `list` models appear in Codex's own picker; `hide` ones are internal (`codex-auto-review`) or unreleased.
fn parse_codex_catalog(stdout: &str) -> Result<Vec<String>> {
    let catalog: CodexCatalog = serde_json::from_str(stdout.trim())
        .context("codex debug models printed unexpected JSON")?;
    Ok(catalog
        .models
        .into_iter()
        .filter(|m| m.visibility == "list")
        .map(|m| m.slug)
        .collect())
}

/// Constructed only via [`CliClient::locate`], which resolves the binary once so a request never has to tell "not installed" from "installed but erroring".
pub struct CliClient {
    binary: PathBuf,
    program: CliProgram,
    /// `--model` value. `None` uses the CLI's own default model.
    model: Option<String>,
}

impl CliClient {
    /// Resolve `program` on `$PATH`, or an `Err` naming it. Never substitutes the other CLI.
    ///
    /// `model` is passed through unvalidated: catalog membership does not imply the account may use the model (see [`list_models`]),
    /// so an invalid value surfaces as a normal CLI error on the next call.
    pub fn locate(program: CliProgram, model: Option<String>) -> Result<Self> {
        find_on_path(program.binary_name())
            .map(|binary| Self {
                binary,
                program,
                model,
            })
            .ok_or_else(|| anyhow!("{} not found on $PATH", program.binary_name()))
    }

    pub fn program(&self) -> CliProgram {
        self.program
    }

    /// Build the argv (excluding the binary) for one completion call, split out so the containment flags are unit-testable.
    ///
    /// Fully per-program because the CLIs share no argv shape.
    fn build_args(&self, prompt: &str) -> Vec<String> {
        let mut args: Vec<String> = match self.program {
            CliProgram::Claude => vec![
                // Prompt travels on stdin rather than argv or a temp file so long meetings never
                // hit macOS ARG_MAX, expose transcript text in process listings, or land on disk.
                // `--safe-mode` skips user CLAUDE.md, plugins, hooks, and skills while keeping OAuth auth working (unlike `--bare`).
                "-p".to_string(),
                "--output-format".to_string(),
                "stream-json".to_string(),
                "--verbose".to_string(),
                "--include-partial-messages".to_string(),
                // Transcript content is untrusted and reaches the CLI as plain prompt text on stdin.
                // Lock it down to text output: no built-in tools at all, no MCP servers, no skills,
                // no persisted session file, and ignore local `.claude/` settings so a permissive
                // local Bash rule cannot leak in.
                "--restricted".to_string(),
                "--safe-mode".to_string(),
                "--tools".to_string(),
                String::new(),
                "--strict-mcp-config".to_string(),
                "--disable-slash-commands".to_string(),
                "--no-session-persistence".to_string(),
                "--system-prompt".to_string(),
                CLAUDE_SYSTEM_PROMPT.to_string(),
                "--settings".to_string(),
                CLAUDE_SETTINGS.to_string(),
                // Enhance and chat are extraction calls, so low effort + thinking disabled is faster and cheaper with no real quality loss.
                // Advisory on models that ignore it, so callers still size `response_timeout` for full generation.
                "--effort".to_string(),
                "low".to_string(),
            ],
            CliProgram::CursorAgent => vec![
                "-p".to_string(),
                prompt.to_string(),
                "--output-format".to_string(),
                "json".to_string(),
                // `--trust` clears the "trust this workspace?" prompt, which every call would hit because each gets a fresh scratch cwd.
                // `--sandbox enabled` is the closest equivalent to claude's `--restricted` for the same untrusted-input reason.
                // Never `--force`/`--yolo`: that broad auto-approval would remove the protection the sandbox provides.
                "--trust".to_string(),
                "--sandbox".to_string(),
                "enabled".to_string(),
            ],
            CliProgram::OpenCode => vec![
                "run".to_string(),
                "--format".to_string(),
                "json".to_string(),
                // Drops the user's third-party opencode plugins, which no permission entry covers.
                // Pairs with `OPENCODE_PERMISSION` in [`Self::env`].
                //
                // Never `--auto` (opencode's `--dangerously-skip-permissions`): the input is untrusted.
                "--pure".to_string(),
            ],
            // The user's `config.toml` can set `danger-full-access` and load MCP servers (Gmail, Granola), so it is ignored outright.
            // Disabling `code_mode_host` makes the exec tool fail closed: asked to read a file outside the scratch cwd, the model answers it cannot.
            // The other features are account-level tools (ChatGPT apps, browser, computer use) that `--ignore-user-config` does not drop.
            // `~/.codex/AGENTS.md` still loads and no flag skips it. A scratch `CODEX_HOME` would, but a token refresh there rotates the user's real refresh token.
            // Never `--dangerously-bypass-approvals-and-sandbox` or `--approve-for-me`: the input is untrusted.
            CliProgram::Codex => {
                let mut args: Vec<String> = [
                    "exec",
                    "--json",
                    "--ephemeral",
                    "--skip-git-repo-check",
                    "--ignore-user-config",
                    "--ignore-rules",
                    "--sandbox",
                    "read-only",
                    "-c",
                    "include_apply_patch_tool=false",
                    "-c",
                    r#"web_search="disabled""#,
                    "-c",
                    "skills.include_instructions=false",
                    "-c",
                    "tools.experimental_request_user_input.enabled=false",
                    // Same reason as claude's `--effort low`: these are extraction calls.
                    "-c",
                    r#"model_reasoning_effort="low""#,
                ]
                .map(str::to_string)
                .into();
                for feature in CODEX_DISABLED_FEATURES {
                    args.push("--disable".to_string());
                    args.push(feature.to_string());
                }
                args
            }
            // `--available-tools` is an allowlist and no tool is named `none`, so the model sees no tools at all, its built-in GitHub MCP tools included.
            // The `--deny-tool` kinds deny every permission request even if a later release turns that filter open.
            // `--disable-builtin-mcps` keeps the GitHub MCP server, which holds the user's GitHub credential, from even connecting.
            // `--no-auto-update` runs the installed version, since each call's scratch `COPILOT_HOME` would otherwise download a fresh update.
            // No `--reasoning-effort`: copilot rejects it outright for `auto` and for models without effort levels, so the scratch home's `settings.json` asks for low effort instead.
            // Never `--allow-all`, `--yolo`, `--allow-all-tools` or `--trust-folder`: the input is untrusted.
            CliProgram::Copilot => [
                "-p",
                prompt,
                "--output-format",
                "json",
                "--available-tools=none",
                "--deny-tool=shell",
                "--deny-tool=write",
                "--deny-tool=read",
                "--deny-tool=url",
                "--deny-tool=memory",
                "--disable-builtin-mcps",
                "--no-custom-instructions",
                "--no-ask-user",
                "--sync-session=off",
                "--no-auto-update",
                "--disable-client-telemetry",
            ]
            .map(str::to_string)
            .into(),
            // `--agent` runs the tool-less agent [`Self::spawn`] writes into the scratch cwd, and fails the call if it is missing.
            // `--no-server` keeps the call out of a shared agy server, which runs with its own settings and outlives the process.
            // No `--effort`: agy rejects it beside `--model` and on default models without adjustable effort such as Orchestrator.
            // Never `--dangerously-skip-permissions` or `--mode auto`: the input is untrusted.
            CliProgram::Agy => [
                "-p",
                prompt,
                "--output-format",
                "stream-json",
                "--agent",
                AGY_AGENT_NAME,
                "--settings",
                AGY_SETTINGS,
                "--sandbox",
                "--disable-slash-commands",
                "--no-server",
            ]
            .map(str::to_string)
            .into(),
        };
        if let Some(model) = &self.model {
            args.push("--model".to_string());
            args.push(model.clone());
        }
        // opencode takes the prompt as a trailing positional after every flag.
        // codex takes `-` to read the prompt from stdin so long transcripts never hit ARG_MAX.
        match self.program {
            CliProgram::OpenCode => args.push(prompt.to_string()),
            CliProgram::Codex => args.push("-".to_string()),
            CliProgram::Claude
            | CliProgram::CursorAgent
            | CliProgram::Copilot
            | CliProgram::Agy => {}
        }
        args
    }

    fn pipes_stdin(&self) -> bool {
        matches!(self.program, CliProgram::Claude | CliProgram::Codex)
    }

    /// Environment overrides for one completion call, on top of the inherited environment.
    ///
    /// `claude` disables auto-update, telemetry, and extended thinking on extraction calls.
    /// `opencode` relies on `OPENCODE_PERMISSION` `{"*":"deny"}` because its containment is not expressible in argv:
    /// a bare `opencode run` loads the user's global MCP servers, and denying all tools drops input tokens from ~35k to ~2.2k.
    fn env(&self) -> &'static [(&'static str, &'static str)] {
        match self.program {
            CliProgram::Claude => CLAUDE_ENV,
            CliProgram::OpenCode => &[("OPENCODE_PERMISSION", r#"{"*":"deny"}"#)],
            CliProgram::CursorAgent | CliProgram::Codex | CliProgram::Copilot | CliProgram::Agy => {
                &[]
            }
        }
    }

    fn spawn(&self, req: &ChatRequest) -> Result<StreamState> {
        // Confine the subprocess cwd to an empty scratch dir with nothing sensitive to read.
        let scratch = ScratchDir::create()?;
        if self.program == CliProgram::Agy {
            write_agy_agent(scratch.path())?;
        }

        let prompt = flatten(&req.messages);

        let mut cmd = tokio::process::Command::new(&self.binary);
        cmd.kill_on_drop(true)
            .current_dir(scratch.path())
            .args(self.build_args(&prompt))
            .envs(self.env().iter().copied())
            .stdin(if self.pipes_stdin() {
                std::process::Stdio::piped()
            } else {
                std::process::Stdio::null()
            })
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if self.program == CliProgram::Copilot {
            let home = isolated_copilot_home(scratch.path(), user_copilot_home())?;
            cmd.env("COPILOT_HOME", home);
            for var in COPILOT_STRIPPED_ENV {
                cmd.env_remove(var);
            }
        }

        let mut child = cmd
            .spawn()
            .with_context(|| format!("failed to spawn {} CLI", self.program.binary_name()))?;
        let stdin_task = if self.pipes_stdin() {
            let stdin = child.stdin.take().ok_or_else(|| {
                anyhow!("{} CLI stdin pipe unavailable", self.program.binary_name())
            })?;
            // Write on a separate task so prompts larger than the OS pipe buffer never deadlock stdout reads.
            Some(tokio::spawn(write_stdin(stdin, prompt.into_bytes())))
        } else {
            None
        };
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("{} CLI stdout pipe unavailable", self.program.binary_name()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| anyhow!("{} CLI stderr pipe unavailable", self.program.binary_name()))?;

        // Drain stderr concurrently so verbose warnings cannot fill the pipe and deadlock the child.
        let stderr_task = tokio::spawn(read_stderr_bounded(stderr));

        Ok(StreamState {
            lines: Some(BufReader::new(stdout).lines()),
            child: Some(child),
            stdin_task,
            stderr_task: Some(stderr_task),
            scratch: Some(scratch),
            program: self.program,
            parser: LineParser::new(self.program),
            deadline: tokio::time::Instant::now() + CLI_TIMEOUT,
            finished: false,
        })
    }
}

/// Owned temp cwd that deletes itself when dropped (completion, error, or cancelled stream).
struct ScratchDir(PathBuf);

impl ScratchDir {
    fn create() -> Result<Self> {
        use std::os::unix::fs::DirBuilderExt;
        let path = std::env::temp_dir().join(format!("yogurt-cli-llm-{}", uuid_v4_ish()));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)
            .with_context(|| format!("failed to create scratch dir {}", path.display()))?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn write_stdin(mut stdin: ChildStdin, bytes: Vec<u8>) -> std::io::Result<()> {
    stdin.write_all(&bytes).await?;
    stdin.flush().await?;
    stdin.shutdown().await?;
    Ok(())
}

async fn read_stderr_bounded(mut stderr: ChildStderr) -> Vec<u8> {
    let mut collected = Vec::new();
    let mut buf = [0u8; 4096];
    while let Ok(n) = stderr.read(&mut buf).await {
        if n == 0 {
            break;
        }
        if collected.len() < MAX_STDERR_BYTES {
            let take = (MAX_STDERR_BYTES - collected.len()).min(n);
            collected.extend_from_slice(&buf[..take]);
        }
    }
    collected
}

/// Live subprocess state held by the returned `BoxStream`.
/// Field order ensures the pipe closes and the child is killed before `scratch` is removed on drop.
struct StreamState {
    lines: Option<Lines<BufReader<ChildStdout>>>,
    child: Option<Child>,
    stdin_task: Option<JoinHandle<std::io::Result<()>>>,
    stderr_task: Option<JoinHandle<Vec<u8>>>,
    scratch: Option<ScratchDir>,
    program: CliProgram,
    parser: LineParser,
    deadline: tokio::time::Instant,
    finished: bool,
}

impl Drop for StreamState {
    fn drop(&mut self) {
        self.lines.take();
        if let Some(task) = self.stdin_task.take() {
            task.abort();
        }
        self.child.take();
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
        self.scratch.take();
    }
}

impl StreamState {
    /// Verifies that the full prompt reached stdin without write errors before accepting a
    /// successful result. Called only on success paths so CLI errors (`is_error: true`,
    /// bad flags, auth failures) are never masked by a broken stdin pipe.
    async fn verify_stdin_written(&mut self) -> Result<()> {
        let Some(mut task) = self.stdin_task.take() else {
            return Ok(());
        };
        let name = self.program.binary_name();
        let grace_deadline = (tokio::time::Instant::now() + STDIN_FINISH_GRACE).min(self.deadline);
        match tokio::time::timeout_at(grace_deadline, &mut task).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(e))) => Err(anyhow!("failed to write prompt to {name} CLI stdin: {e}")),
            Ok(Err(e)) => Err(anyhow!("{name} CLI stdin writer failed: {e}")),
            Err(_) => {
                task.abort();
                Err(anyhow!(
                    "{name} CLI returned a result before reading the full prompt"
                ))
            }
        }
    }

    /// Let a child that already emitted its terminal JSON result exit cleanly in the background
    /// so the caller finishes without waiting for runtime teardown (~300-600 ms on Node/Bun CLIs).
    fn finish_gracefully(&mut self) {
        self.lines.take();
        if let Some(task) = self.stdin_task.take() {
            task.abort();
        }
        let child = self.child.take();
        let stderr_task = self.stderr_task.take();
        let scratch = self.scratch.take();
        if let Some(mut child) = child {
            tokio::spawn(async move {
                let _ = tokio::time::timeout(TEARDOWN_GRACE, child.wait()).await;
                drop(child);
                if let Some(task) = stderr_task {
                    task.abort();
                }
                drop(scratch);
            });
        } else if let Some(task) = stderr_task {
            task.abort();
        }
    }

    fn kill_now(&mut self) {
        self.lines.take();
        if let Some(task) = self.stdin_task.take() {
            task.abort();
        }
        self.child.take();
        if let Some(task) = self.stderr_task.take() {
            task.abort();
        }
        self.scratch.take();
    }

    async fn next_chunk(&mut self) -> Option<Result<ChatChunk>> {
        if self.finished {
            return None;
        }
        let name = self.program.binary_name();
        loop {
            let next_line = match self.lines.as_mut() {
                Some(lines) => tokio::time::timeout_at(self.deadline, lines.next_line()).await,
                None => {
                    self.finished = true;
                    return None;
                }
            };
            match next_line {
                Err(_) => {
                    self.finished = true;
                    self.kill_now();
                    return Some(Err(anyhow!(
                        "{name} CLI timed out after {}s",
                        CLI_TIMEOUT.as_secs()
                    )));
                }
                Ok(Err(e)) => {
                    self.finished = true;
                    self.kill_now();
                    return Some(Err(anyhow!("failed to read {name} CLI stdout: {e}")));
                }
                Ok(Ok(Some(line))) => match self.parser.feed_line(&line) {
                    Ok(LineAction::Continue) => continue,
                    Ok(LineAction::Delta(delta)) => {
                        return Some(Ok(ChatChunk {
                            delta,
                            done: false,
                            truncated: false,
                            usage: None,
                        }));
                    }
                    Ok(LineAction::Finish { delta, usage }) => {
                        self.finished = true;
                        if let Err(e) = self.verify_stdin_written().await {
                            self.kill_now();
                            return Some(Err(e));
                        }
                        self.finish_gracefully();
                        return Some(Ok(ChatChunk {
                            delta,
                            done: true,
                            truncated: false,
                            usage,
                        }));
                    }
                    Err(e) => {
                        self.finished = true;
                        self.kill_now();
                        return Some(Err(e));
                    }
                },
                Ok(Ok(None)) => {
                    self.finished = true;
                    self.lines.take();
                    let status = match self.child.take() {
                        Some(mut child) => {
                            match tokio::time::timeout_at(self.deadline, child.wait()).await {
                                Ok(Ok(status)) => status,
                                Ok(Err(e)) => {
                                    self.kill_now();
                                    return Some(Err(anyhow!(
                                        "failed waiting for {name} CLI: {e}"
                                    )));
                                }
                                Err(_) => {
                                    drop(child);
                                    self.kill_now();
                                    return Some(Err(anyhow!(
                                        "{name} CLI timed out after {}s",
                                        CLI_TIMEOUT.as_secs()
                                    )));
                                }
                            }
                        }
                        None => return None,
                    };
                    let stderr = match self.stderr_task.take() {
                        Some(task) => tokio::time::timeout_at(self.deadline, task)
                            .await
                            .ok()
                            .and_then(Result::ok)
                            .unwrap_or_default(),
                        None => Vec::new(),
                    };
                    self.scratch.take();
                    return match self.parser.finish_eof(&stderr, status) {
                        Ok(opt) => {
                            if let Err(e) = self.verify_stdin_written().await {
                                return Some(Err(e));
                            }
                            match opt {
                                Some((delta, usage)) => Some(Ok(ChatChunk {
                                    delta,
                                    done: true,
                                    truncated: false,
                                    usage,
                                })),
                                None => Some(Ok(ChatChunk {
                                    delta: String::new(),
                                    done: true,
                                    truncated: false,
                                    usage: None,
                                })),
                            }
                        }
                        Err(e) => {
                            if let Some(task) = self.stdin_task.take() {
                                task.abort();
                            }
                            Some(Err(e))
                        }
                    };
                }
            }
        }
    }
}

#[async_trait]
impl LlmClient for CliClient {
    /// `"cli:claude"`, or `"cli:claude:haiku"` when a `--model` override is set.
    /// `test_provider` echoes this as the Settings Test verdict, so the suffix shows the override was exercised.
    fn model_name(&self) -> String {
        match &self.model {
            Some(model) => format!("cli:{}:{model}", self.program.binary_name()),
            None => format!("cli:{}", self.program.binary_name()),
        }
    }

    async fn complete(&self, req: ChatRequest) -> Result<ChatResponse> {
        let mut stream = self.stream(req).await?;
        let mut content = String::new();
        let mut usage = None;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            content.push_str(&chunk.delta);
            usage = chunk.usage.or(usage);
            if chunk.done {
                break;
            }
        }
        Ok(ChatResponse {
            content,
            model: self.model_name(),
            usage,
        })
    }

    fn response_timeout(&self) -> Duration {
        // `codex`, `copilot` and `cursor-agent` emit their answer only once a turn completes, and `claude --model haiku`
        // can spend ~90 s thinking before its first text delta.
        crate::GENERATION_TIMEOUT
    }

    async fn stream(&self, req: ChatRequest) -> Result<BoxStream<'static, Result<ChatChunk>>> {
        let state = self.spawn(&req)?;
        let s = stream::unfold(state, |mut state| async move {
            let next = state.next_chunk().await?;
            Some((next, state))
        });
        Ok(s.boxed())
    }
}

#[derive(Deserialize)]
struct CliResult {
    #[serde(default)]
    is_error: Option<bool>,
    #[serde(default)]
    result: Option<String>,
}

/// One line of `claude --output-format stream-json --verbose --include-partial-messages`
/// (or a legacy single-object `--output-format json` payload without `"type"`).
#[derive(Deserialize)]
struct ClaudeLine {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    event: Option<ClaudeStreamEvent>,
    #[serde(default)]
    is_error: Option<bool>,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    usage: Option<ClaudeUsage>,
}

#[derive(Deserialize)]
struct ClaudeStreamEvent {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    delta: Option<ClaudeDelta>,
}

#[derive(Deserialize)]
struct ClaudeDelta {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct ClaudeUsage {
    #[serde(default)]
    input_tokens: i64,
    #[serde(default)]
    cache_creation_input_tokens: i64,
    #[serde(default)]
    cache_read_input_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
}

impl ClaudeUsage {
    fn into_usage(self) -> Option<Usage> {
        let input_tokens =
            self.input_tokens + self.cache_creation_input_tokens + self.cache_read_input_tokens;
        (input_tokens > 0 || self.output_tokens > 0).then_some(Usage {
            input_tokens,
            output_tokens: self.output_tokens,
        })
    }
}

/// One line of `opencode run --format json` output.
/// Only `"text"` (answer chunk in `part`) and `"error"` (in `error`) matter.
/// Other event types are ignored since opencode may add more, and `reasoning` must not be concatenated into the result.
#[derive(Deserialize)]
struct OpenCodeEvent {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    part: Option<OpenCodePart>,
    #[serde(default)]
    error: Option<OpenCodeError>,
}

#[derive(Deserialize)]
struct OpenCodePart {
    #[serde(default)]
    id: String,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct OpenCodeError {
    #[serde(default)]
    name: String,
    #[serde(default)]
    data: OpenCodeErrorData,
}

#[derive(Deserialize, Default)]
struct OpenCodeErrorData {
    #[serde(default)]
    message: String,
}

/// One line of `codex exec --json` output.
/// A top-level `error` line is not fatal on its own because Codex prints one per retry, so it only explains a turn that never completes.
#[derive(Deserialize)]
struct CodexEvent {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    item: Option<CodexItem>,
    #[serde(default)]
    error: Option<CodexError>,
    /// Set on a top-level `error` line.
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    usage: Option<CodexUsage>,
}

#[derive(Deserialize)]
struct CodexUsage {
    #[serde(default)]
    input_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
}

impl CodexUsage {
    fn into_usage(self) -> Option<Usage> {
        (self.input_tokens > 0 || self.output_tokens > 0).then_some(Usage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
        })
    }
}

#[derive(Deserialize)]
struct CodexItem {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct CodexError {
    #[serde(default)]
    message: String,
}

/// One line of `copilot --output-format json` output.
/// Only `assistant.message` and the closing `result` matter. The rest are session bookkeeping.
#[derive(Deserialize)]
struct CopilotEvent {
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    data: Option<CopilotMessage>,
    /// Set on the closing `result` line.
    #[serde(rename = "exitCode")]
    exit_code: Option<i32>,
}

#[derive(Deserialize)]
struct CopilotMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    phase: String,
}

#[derive(Debug, PartialEq, Eq)]
enum LineAction {
    Continue,
    Delta(String),
    Finish { delta: String, usage: Option<Usage> },
}

/// Incremental stdout parser for one CLI invocation.
/// Shared by the live async stream and [`interpret_output`] so every wire shape and stdout-before-exit-status rule is unit-tested without spawning a process.
enum LineParser {
    Claude {
        emitted_any_delta: bool,
        emitted_non_ws: bool,
    },
    CursorAgent {
        buf: String,
    },
    OpenCode {
        saw_event: bool,
        emitted_any: bool,
        parts: HashMap<String, String>,
    },
    Codex {
        last_message: Option<String>,
        last_error: Option<String>,
    },
    Copilot {
        last_message: Option<String>,
    },
    Agy {
        emitted_any_delta: bool,
        emitted_non_ws: bool,
        failed_status: Option<String>,
    },
}

impl LineParser {
    fn new(program: CliProgram) -> Self {
        match program {
            CliProgram::Claude => Self::Claude {
                emitted_any_delta: false,
                emitted_non_ws: false,
            },
            CliProgram::CursorAgent => Self::CursorAgent { buf: String::new() },
            CliProgram::OpenCode => Self::OpenCode {
                saw_event: false,
                emitted_any: false,
                parts: HashMap::new(),
            },
            CliProgram::Codex => Self::Codex {
                last_message: None,
                last_error: None,
            },
            CliProgram::Copilot => Self::Copilot { last_message: None },
            CliProgram::Agy => Self::Agy {
                emitted_any_delta: false,
                emitted_non_ws: false,
                failed_status: None,
            },
        }
    }

    fn feed_line(&mut self, line: &str) -> Result<LineAction> {
        match self {
            Self::Claude {
                emitted_any_delta,
                emitted_non_ws,
            } => {
                let Ok(parsed) = serde_json::from_str::<ClaudeLine>(line.trim()) else {
                    return Ok(LineAction::Continue);
                };
                match parsed.r#type.as_str() {
                    "stream_event" => {
                        if let Some(ev) = parsed.event {
                            if ev.r#type == "content_block_delta" {
                                if let Some(delta) = ev.delta {
                                    if delta.r#type == "text_delta" && !delta.text.is_empty() {
                                        *emitted_any_delta = true;
                                        *emitted_non_ws |= !delta.text.trim().is_empty();
                                        return Ok(LineAction::Delta(delta.text));
                                    }
                                }
                            }
                        }
                        Ok(LineAction::Continue)
                    }
                    "result" => finish_claude_result(
                        parsed.is_error.unwrap_or(false),
                        parsed.result.unwrap_or_default(),
                        parsed.usage.and_then(ClaudeUsage::into_usage),
                        *emitted_any_delta,
                        *emitted_non_ws,
                    ),
                    // Single-object `--output-format json` fallback when no `"type"` discriminator is present.
                    "" if parsed.is_error.is_some() || parsed.result.is_some() => {
                        finish_claude_result(
                            parsed.is_error.unwrap_or(false),
                            parsed.result.unwrap_or_default(),
                            parsed.usage.and_then(ClaudeUsage::into_usage),
                            *emitted_any_delta,
                            *emitted_non_ws,
                        )
                    }
                    _ => Ok(LineAction::Continue),
                }
            }
            Self::CursorAgent { buf } => {
                if !buf.is_empty() {
                    buf.push('\n');
                }
                buf.push_str(line);
                let Ok(parsed) = serde_json::from_str::<CliResult>(buf.trim()) else {
                    return Ok(LineAction::Continue);
                };
                if parsed.is_error.is_none() && parsed.result.is_none() {
                    return Ok(LineAction::Continue);
                }
                let result = parsed.result.unwrap_or_default();
                if parsed.is_error.unwrap_or(false) {
                    bail!("cursor-agent CLI reported an error: {result}");
                }
                if result.trim().is_empty() {
                    bail!("cursor-agent CLI returned no text output");
                }
                Ok(LineAction::Finish {
                    delta: result,
                    usage: None,
                })
            }
            Self::OpenCode {
                saw_event,
                emitted_any,
                parts,
            } => {
                let Ok(event) = serde_json::from_str::<OpenCodeEvent>(line.trim()) else {
                    // opencode also writes ANSI/banner noise to stdout. A real failure still arrives as an `error` event.
                    return Ok(LineAction::Continue);
                };
                *saw_event = true;
                match event.r#type.as_str() {
                    "error" => {
                        let e = event.error.unwrap_or(OpenCodeError {
                            name: String::new(),
                            data: OpenCodeErrorData::default(),
                        });
                        let detail = if e.data.message.is_empty() {
                            e.name
                        } else {
                            e.data.message
                        };
                        bail!("opencode CLI reported an error: {}", detail.trim());
                    }
                    "text" => {
                        let Some(part) = event.part else {
                            return Ok(LineAction::Continue);
                        };
                        // Text parts are keyed by `part.id`, so growing snapshots stream only the newly appended suffix.
                        let delta = match parts.get(&part.id) {
                            Some(prev) => part
                                .text
                                .strip_prefix(prev.as_str())
                                .unwrap_or("")
                                .to_string(),
                            None => part.text.clone(),
                        };
                        parts.insert(part.id, part.text);
                        if delta.is_empty() {
                            Ok(LineAction::Continue)
                        } else {
                            *emitted_any = true;
                            Ok(LineAction::Delta(delta))
                        }
                    }
                    _ => Ok(LineAction::Continue),
                }
            }
            Self::Codex {
                last_message,
                last_error,
            } => {
                let Ok(event) = serde_json::from_str::<CodexEvent>(line.trim()) else {
                    return Ok(LineAction::Continue);
                };
                match event.r#type.as_str() {
                    "turn.failed" => {
                        let raw = event.error.map(|e| e.message).unwrap_or_default();
                        bail!("codex CLI reported an error: {}", codex_error_detail(&raw));
                    }
                    "error" => {
                        *last_error = event.message;
                        Ok(LineAction::Continue)
                    }
                    "item.completed" => {
                        if let Some(item) = event.item.filter(|i| i.r#type == "agent_message") {
                            *last_message = Some(item.text);
                        }
                        Ok(LineAction::Continue)
                    }
                    // The model may send a progress note before its answer, so only `turn.completed` commits the last `agent_message`.
                    "turn.completed" => match last_message.take() {
                        Some(text) if !text.trim().is_empty() => Ok(LineAction::Finish {
                            delta: text,
                            usage: event.usage.and_then(CodexUsage::into_usage),
                        }),
                        _ => bail!("codex CLI returned no text output"),
                    },
                    _ => Ok(LineAction::Continue),
                }
            }
            Self::Copilot { last_message } => {
                let Ok(event) = serde_json::from_str::<CopilotEvent>(line.trim()) else {
                    return Ok(LineAction::Continue);
                };
                match event.r#type.as_str() {
                    "assistant.message" => {
                        if let Some(msg) = event.data.filter(|m| m.phase != "commentary") {
                            *last_message = Some(msg.content);
                        }
                        Ok(LineAction::Continue)
                    }
                    // Progress notes arrive in the `commentary` phase; only a `result` with exit code 0 commits the answer.
                    "result" if event.exit_code == Some(0) => match last_message.take() {
                        Some(text) if !text.trim().is_empty() => Ok(LineAction::Finish {
                            delta: text,
                            usage: None,
                        }),
                        _ => bail!("copilot CLI returned no text output"),
                    },
                    _ => Ok(LineAction::Continue),
                }
            }
            Self::Agy {
                emitted_any_delta,
                emitted_non_ws,
                failed_status,
            } => {
                let Ok(parsed) = serde_json::from_str::<AgyLine>(line.trim()) else {
                    return Ok(LineAction::Continue);
                };
                match parsed.event.as_str() {
                    "step_update" => {
                        if let Some(update) = parsed.step_update {
                            if update.step_type == "agent_response" && !update.text_delta.is_empty()
                            {
                                *emitted_any_delta = true;
                                *emitted_non_ws |= !update.text_delta.trim().is_empty();
                                return Ok(LineAction::Delta(update.text_delta));
                            }
                        }
                        Ok(LineAction::Continue)
                    }
                    "result" => {
                        let Some(res) = parsed.result else {
                            return Ok(LineAction::Continue);
                        };
                        finish_agy_result(res, *emitted_any_delta, *emitted_non_ws, failed_status)
                    }
                    // Single-object `--output-format json` fallback when no `"event"` discriminator is present.
                    "" if parsed.status.is_some() => finish_agy_result(
                        AgyResult {
                            status: parsed.status.unwrap_or_default(),
                            response: parsed.response,
                            error: parsed.error,
                            usage: parsed.usage,
                        },
                        *emitted_any_delta,
                        *emitted_non_ws,
                        failed_status,
                    ),
                    _ => Ok(LineAction::Continue),
                }
            }
        }
    }

    /// Called only when stdout reaches EOF without a terminal [`LineAction::Finish`].
    fn finish_eof(
        &mut self,
        stderr: &[u8],
        status: std::process::ExitStatus,
    ) -> Result<Option<(String, Option<Usage>)>> {
        match self {
            Self::Claude { .. } => {
                let stderr = String::from_utf8_lossy(stderr);
                bail!("claude CLI exited with {status}: {}", stderr.trim());
            }
            Self::CursorAgent { .. } => {
                let stderr = String::from_utf8_lossy(stderr);
                bail!("cursor-agent CLI exited with {status}: {}", stderr.trim());
            }
            Self::OpenCode {
                saw_event,
                emitted_any,
                ..
            } => {
                if !*saw_event {
                    let stderr = String::from_utf8_lossy(stderr);
                    bail!("opencode CLI exited with {status}: {}", stderr.trim());
                }
                if !*emitted_any {
                    bail!("opencode CLI returned no text output");
                }
                Ok(None)
            }
            Self::Codex { last_error, .. } => {
                if let Some(raw) = last_error.take() {
                    bail!("codex CLI reported an error: {}", codex_error_detail(&raw));
                }
                let stderr = String::from_utf8_lossy(stderr);
                bail!("codex CLI exited with {status}: {}", stderr.trim());
            }
            Self::Copilot { .. } => {
                let stderr = String::from_utf8_lossy(stderr);
                let detail = stderr.trim();
                if let Some(message) = detail.strip_prefix("Error: ") {
                    bail!("copilot CLI reported an error: {message}");
                }
                if detail.is_empty() {
                    bail!("copilot CLI exited with {status} and printed no error");
                }
                bail!("copilot CLI exited with {status}: {detail}")
            }
            Self::Agy { failed_status, .. } => {
                let stderr = String::from_utf8_lossy(stderr);
                let detail = stderr.trim();
                if let Some(agy_status) = failed_status.take() {
                    if !detail.is_empty() {
                        bail!("agy CLI reported an error: {detail}");
                    }
                    if !agy_status.trim().is_empty() {
                        bail!("agy CLI ended with status {agy_status} ({status})");
                    }
                    bail!("agy CLI exited with {status} and printed no error");
                }
                bail!("agy CLI exited with {status}: {detail}")
            }
        }
    }
}

fn finish_claude_result(
    is_error: bool,
    result: String,
    usage: Option<Usage>,
    emitted_any_delta: bool,
    emitted_non_ws: bool,
) -> Result<LineAction> {
    if is_error {
        bail!("claude CLI reported an error: {result}");
    }
    if emitted_any_delta {
        if !emitted_non_ws && result.trim().is_empty() {
            bail!("claude CLI returned no text output");
        }
        return Ok(LineAction::Finish {
            delta: String::new(),
            usage,
        });
    }
    if result.trim().is_empty() {
        bail!("claude CLI returned no text output");
    }
    Ok(LineAction::Finish {
        delta: result,
        usage,
    })
}

/// Turn a finished process's stdout, stderr and exit status into the completion text or an error.
/// Pure so the stdout-before-exit-status rule is testable without a subprocess.
#[cfg(test)]
fn interpret_output(
    program: CliProgram,
    stdout: &[u8],
    stderr: &[u8],
    status: std::process::ExitStatus,
) -> Result<String> {
    let stdout = String::from_utf8_lossy(stdout);
    let mut parser = LineParser::new(program);
    let mut out = String::new();
    for line in stdout.lines() {
        match parser.feed_line(line)? {
            LineAction::Continue => {}
            LineAction::Delta(delta) => out.push_str(&delta),
            LineAction::Finish { delta, .. } => {
                out.push_str(&delta);
                return Ok(out);
            }
        }
    }
    if let Some((delta, _)) = parser.finish_eof(stderr, status)? {
        out.push_str(&delta);
    }
    Ok(out)
}

/// One line of `agy -p --output-format stream-json`
/// (or a single-object `--output-format json` payload without `"event"`).
#[derive(Deserialize)]
struct AgyLine {
    #[serde(default)]
    event: String,
    #[serde(default)]
    step_update: Option<AgyStepUpdate>,
    #[serde(default)]
    result: Option<AgyResult>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    response: String,
    #[serde(default)]
    error: String,
    #[serde(default)]
    usage: Option<AgyUsage>,
}

#[derive(Deserialize)]
struct AgyStepUpdate {
    #[serde(default)]
    step_type: String,
    #[serde(default)]
    text_delta: String,
}

#[derive(Deserialize)]
struct AgyResult {
    #[serde(default)]
    status: String,
    #[serde(default)]
    response: String,
    #[serde(default)]
    error: String,
    #[serde(default)]
    usage: Option<AgyUsage>,
}

#[derive(Deserialize)]
struct AgyUsage {
    #[serde(default)]
    input_tokens: i64,
    #[serde(default)]
    output_tokens: i64,
}

impl AgyUsage {
    fn into_usage(self) -> Option<Usage> {
        (self.input_tokens > 0 || self.output_tokens > 0).then_some(Usage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
        })
    }
}

fn finish_agy_result(
    res: AgyResult,
    emitted_any_delta: bool,
    emitted_non_ws: bool,
    failed_status: &mut Option<String>,
) -> Result<LineAction> {
    if res.status != "SUCCESS" {
        let error = res.error.trim();
        if !error.is_empty() {
            bail!("agy CLI reported an error: {error}");
        }
        // Defer to `finish_eof` so stderr or the terminal status names the failure.
        *failed_status = Some(res.status);
        return Ok(LineAction::Continue);
    }
    let usage = res.usage.and_then(AgyUsage::into_usage);
    if emitted_any_delta {
        if !emitted_non_ws && res.response.trim().is_empty() {
            bail!("agy CLI returned no text output");
        }
        return Ok(LineAction::Finish {
            delta: String::new(),
            usage,
        });
    }
    if res.response.trim().is_empty() {
        bail!("agy CLI returned no text output");
    }
    Ok(LineAction::Finish {
        delta: res.response,
        usage,
    })
}

/// Write [`AGY_AGENT_FILE`] where `agy --agent` looks for a project agent.
fn write_agy_agent(scratch: &std::path::Path) -> Result<()> {
    let dir = scratch.join(".agents").join("agents");
    std::fs::create_dir_all(&dir).with_context(|| format!("failed to create {}", dir.display()))?;
    let file = dir.join(format!("{AGY_AGENT_NAME}.md"));
    std::fs::write(&file, AGY_AGENT_FILE)
        .with_context(|| format!("failed to write {}", file.display()))
}

fn codex_error_detail(raw: &str) -> String {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| raw.trim().to_string())
}

/// The user's copilot state dir: `$COPILOT_HOME`, else `~/.copilot`.
fn user_copilot_home() -> Option<PathBuf> {
    std::env::var_os("COPILOT_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".copilot")))
}

/// A fresh `COPILOT_HOME` under `scratch` holding only a copy of the user's `config.json`, which records their login,
/// and a `settings.json` asking for low reasoning effort.
///
/// The user's own home would hand the call their MCP servers (`mcp-config.json`), saved tool approvals, skills and plugins,
/// and copilot would keep the prompt in its session history there for good.
/// The scratch copy goes when `scratch` does.
fn isolated_copilot_home(scratch: &std::path::Path, user_home: Option<PathBuf>) -> Result<PathBuf> {
    let home = scratch.join(".copilot-home");
    std::fs::create_dir(&home).with_context(|| format!("failed to create {}", home.display()))?;
    if let Some(config) = user_home
        .map(|h| h.join("config.json"))
        .filter(|p| p.is_file())
    {
        std::fs::copy(&config, home.join("config.json"))
            .with_context(|| format!("failed to copy {}", config.display()))?;
    }
    // Same reason as claude's `--effort low`. Copilot documents it as applying only to models that support it, and ignores it under `auto`.
    let settings = home.join("settings.json");
    std::fs::write(&settings, r#"{"effortLevel":"low"}"#)
        .with_context(|| format!("failed to write {}", settings.display()))?;
    Ok(home)
}

/// Each call is a fresh process, so the full history goes every time.
fn flatten(messages: &[ChatMessage]) -> String {
    messages
        .iter()
        .map(|m| format!("[{}]\n{}", m.role, m.content))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `$PATH` lookup for an executable file named `name`.
fn find_on_path(name: &str) -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).find_map(|dir| {
        let candidate = dir.join(name);
        let meta = std::fs::metadata(&candidate).ok()?;
        (meta.is_file() && meta.permissions().mode() & 0o111 != 0).then_some(candidate)
    })
}

/// Unique suffix for a scratch dir name, from the process id plus a counter.
fn uuid_v4_ish() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Verbatim head of a live `cursor-agent --list-models` run plus a hypothetical prose footer.
    #[test]
    fn parse_model_list_takes_ids_only() {
        let stdout = "Available models\n\
                      \n\
                      auto - Auto (default)\n\
                      gpt-5.3-codex-low - Codex 5.3 Low\n\
                      composer-2.5-fast - Composer 2.5 Fast\n\
                      claude-opus-5-thinking-high - Claude Opus 5 1M Thinking\n\
                      \n\
                      Some note - about something else\n";
        assert_eq!(
            parse_model_list(stdout),
            vec![
                "auto",
                "gpt-5.3-codex-low",
                "composer-2.5-fast",
                "claude-opus-5-thinking-high",
            ]
        );
    }

    #[test]
    fn claude_and_copilot_lack_a_model_list_command() {
        assert_eq!(CliProgram::Claude.list_models_args(), None);
        assert_eq!(CliProgram::Copilot.list_models_args(), None);
        assert_eq!(
            CliProgram::CursorAgent.list_models_args(),
            Some(&["--list-models"][..])
        );
        assert_eq!(
            CliProgram::OpenCode.list_models_args(),
            Some(&["models"][..])
        );
        assert_eq!(
            CliProgram::Codex.list_models_args(),
            Some(&["debug", "models", "-c", r#"model_provider="openai""#][..])
        );
    }

    /// Trimmed from a live `codex debug models` run on codex-cli 0.155.1.
    #[test]
    fn parse_codex_catalog_keeps_listed_models_only() {
        let stdout = r#"{"models":[
            {"slug":"gpt-6-astra","display_name":"GPT-6 Astra","visibility":"list","priority":1},
            {"slug":"gpt-reserve","visibility":"hide"},
            {"slug":"gpt-5.6-luna","visibility":"list"},
            {"slug":"codex-auto-review","visibility":"hide"}
        ]}"#;
        assert_eq!(
            parse_codex_catalog(stdout).unwrap(),
            vec!["gpt-6-astra", "gpt-5.6-luna"]
        );
        assert!(parse_codex_catalog("not json").is_err());
    }

    /// Every flag that hands the model a tool or the user's permissive config must stay off, and no bypass flag may appear.
    #[test]
    fn build_args_locks_codex_down() {
        let codex = CliClient {
            binary: PathBuf::from("codex"),
            program: CliProgram::Codex,
            model: Some("gpt-5.6-luna".to_string()),
        };
        let args = codex.build_args("[user]\nhi");
        assert_eq!(args[0], "exec");
        for flag in [
            "--json",
            "--ephemeral",
            "--ignore-user-config",
            "--ignore-rules",
        ] {
            assert!(args.contains(&flag.to_string()), "missing {flag}");
        }
        let sandbox = args.iter().position(|a| a == "--sandbox").unwrap();
        assert_eq!(args[sandbox + 1], "read-only");
        for feature in [
            "code_mode_host",
            "shell_tool",
            "apps",
            "plugins",
            "computer_use",
        ] {
            assert!(
                args.windows(2)
                    .any(|w| w[0] == "--disable" && w[1] == feature),
                "{feature} not disabled"
            );
        }
        assert!(!args
            .iter()
            .any(|a| a.contains("dangerously") || a == "--approve-for-me"));
        let model = args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(args[model + 1], "gpt-5.6-luna");
        assert_eq!(args.last().unwrap(), "-");
    }

    /// Verbatim shape of a live run whose model sent a progress note before answering.
    #[test]
    fn interpret_codex_jsonl_returns_the_last_agent_message() {
        let stdout = concat!(
            r#"{"type":"thread.started","thread_id":"01a1"}"#,
            "\n",
            r#"{"type":"item.completed","item":{"id":"item_0","type":"error","message":"Code Mode is unavailable because code-mode host is disabled."}}"#,
            "\n",
            r#"{"type":"turn.started"}"#,
            "\n",
            r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"Checking the transcript."}}"#,
            "\n",
            r#"{"type":"item.completed","item":{"id":"item_2","type":"agent_message","text":"391"}}"#,
            "\n",
            r#"{"type":"turn.completed","usage":{"input_tokens":22947,"output_tokens":104}}"#,
            "\n",
        );
        let got =
            interpret_output(CliProgram::Codex, stdout.as_bytes(), b"", exit_status(0)).unwrap();
        assert_eq!(got, "391");
    }

    /// Verbatim from a live run with an unknown `--model`: exit 1, the reason only inside `turn.failed`.
    #[test]
    fn interpret_codex_jsonl_unwraps_a_failed_turn() {
        let stdout = concat!(
            r#"{"type":"turn.started"}"#,
            "\n",
            r#"{"type":"error","message":"{\"type\":\"error\",\"status\":400,\"error\":{\"type\":\"invalid_request_error\",\"message\":\"The 'not-a-model' model is not supported when using Codex with a ChatGPT account.\",\"code\":\"model_not_found\"}}"}"#,
            "\n",
            r#"{"type":"turn.failed","error":{"message":"{\"type\":\"error\",\"status\":400,\"error\":{\"type\":\"invalid_request_error\",\"message\":\"The 'not-a-model' model is not supported when using Codex with a ChatGPT account.\",\"code\":\"model_not_found\"}}"}}"#,
            "\n",
        );
        let err = interpret_output(CliProgram::Codex, stdout.as_bytes(), b"", exit_status(1))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "codex CLI reported an error: The 'not-a-model' model is not supported when using Codex with a ChatGPT account."
        );
    }

    /// A process that dies after a progress note, with no `turn.completed`, must not return that note as the answer.
    #[test]
    fn interpret_codex_jsonl_rejects_a_turn_that_never_completed() {
        let stdout = concat!(
            r#"{"type":"turn.started"}"#,
            "\n",
            r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"Checking the transcript."}}"#,
            "\n",
            r#"{"type":"error","message":"stream disconnected before completion"}"#,
            "\n",
        );
        let err = interpret_output(CliProgram::Codex, stdout.as_bytes(), b"", exit_status(1))
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "codex CLI reported an error: stream disconnected before completion"
        );

        let no_error_line = r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"Checking."}}"#;
        let err = interpret_output(
            CliProgram::Codex,
            no_error_line.as_bytes(),
            b"killed",
            exit_status(1),
        )
        .unwrap_err();
        assert!(err.to_string().contains("killed"), "{err}");
    }

    #[test]
    fn interpret_codex_jsonl_falls_back_to_stderr_without_events() {
        let err = interpret_output(
            CliProgram::Codex,
            b"",
            b"Error finding codex home",
            exit_status(1),
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("Error finding codex home"),
            "{err}"
        );
    }

    #[test]
    fn build_args_locks_copilot_down() {
        let copilot = CliClient {
            binary: PathBuf::from("copilot"),
            program: CliProgram::Copilot,
            model: Some("auto".to_string()),
        };
        let args = copilot.build_args("[user]\nhi");
        assert_eq!(args[..2], ["-p", "[user]\nhi"]);
        for flag in [
            "--available-tools=none",
            "--deny-tool=shell",
            "--deny-tool=write",
            "--deny-tool=read",
            "--deny-tool=url",
            "--deny-tool=memory",
            "--disable-builtin-mcps",
            "--no-custom-instructions",
            "--no-ask-user",
            "--sync-session=off",
            "--no-auto-update",
            "--disable-client-telemetry",
        ] {
            assert!(args.contains(&flag.to_string()), "missing {flag}");
        }
        assert!(!args.iter().any(|a| a.starts_with("--allow")
            || a == "--yolo"
            || a == "--trust-folder"
            || a.starts_with("--reasoning-effort")));
        let model = args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(args[model + 1], "auto");
    }

    /// Trimmed from a live copilot 1.0.107 run: a progress note, then the answer, then `result`.
    #[test]
    fn interpret_copilot_jsonl_skips_the_progress_note() {
        let stdout = r###"{"type":"session.mcp_server_status_changed","data":{"serverName":"github-mcp-server","status":"disabled"},"ephemeral":true}
{"type":"assistant.turn_start","data":{"turnId":"0"}}
{"type":"assistant.message","data":{"content":"I'll read the notes first.","phase":"commentary","toolRequests":[]}}
{"type":"assistant.message","data":{"content":"## Decisions\n- Ship it","phase":"final_answer","toolRequests":[]}}
{"type":"assistant.turn_end","data":{"turnId":"0"}}
{"type":"result","sessionId":"72f3","exitCode":0}
"###;
        let text =
            interpret_output(CliProgram::Copilot, stdout.as_bytes(), b"", exit_status(0)).unwrap();
        assert_eq!(
            text,
            "## Decisions
- Ship it"
        );
    }

    /// Seen live: the turn ends on a progress note, so there is no answer to return.
    #[test]
    fn interpret_copilot_jsonl_rejects_a_turn_with_only_a_progress_note() {
        let stdout = r#"{"type":"assistant.message","data":{"content":"I'll check the directory.","phase":"commentary"}}
{"type":"result","exitCode":0}
"#;
        let err = interpret_output(CliProgram::Copilot, stdout.as_bytes(), b"", exit_status(0))
            .unwrap_err();
        assert_eq!(err.to_string(), "copilot CLI returned no text output");
    }

    /// A process that dies mid-turn prints no `result` line, so its message is not an answer.
    #[test]
    fn interpret_copilot_jsonl_rejects_a_run_without_a_result() {
        let stdout =
            r#"{"type":"assistant.message","data":{"content":"partial","phase":"final_answer"}}"#;
        let err = interpret_output(CliProgram::Copilot, stdout.as_bytes(), b"", exit_status(9))
            .unwrap_err();
        assert!(
            err.to_string().starts_with("copilot CLI exited with"),
            "{err}"
        );
    }

    #[test]
    fn interpret_copilot_jsonl_names_a_silent_failure() {
        let stdout = r#"{"type":"result","exitCode":1}"#;
        let err = interpret_output(
            CliProgram::Copilot,
            stdout.as_bytes(),
            b"",
            exit_status(256),
        )
        .unwrap_err();
        assert!(err.to_string().ends_with("and printed no error"), "{err}");
    }

    #[test]
    fn isolated_copilot_home_carries_only_the_login_config_and_low_effort() {
        let root = std::env::temp_dir().join(format!("yogurt-copilot-home-test-{}", uuid_v4_ish()));
        let user = root.join("user");
        let scratch = root.join("scratch");
        std::fs::create_dir_all(&user).unwrap();
        std::fs::create_dir_all(&scratch).unwrap();
        std::fs::write(user.join("config.json"), "{\"login\":1}").unwrap();
        std::fs::write(user.join("mcp-config.json"), "{}").unwrap();

        let home = isolated_copilot_home(&scratch, Some(user.clone())).unwrap();
        assert!(home.starts_with(&scratch));
        let mut files: Vec<_> = std::fs::read_dir(&home)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        files.sort();
        assert_eq!(files, ["config.json", "settings.json"]);
        assert_eq!(
            std::fs::read_to_string(home.join("settings.json")).unwrap(),
            r#"{"effortLevel":"low"}"#
        );

        let bare = root.join("bare");
        std::fs::create_dir_all(&bare).unwrap();
        let home = isolated_copilot_home(&bare, Some(root.join("missing"))).unwrap();
        let files: Vec<_> = std::fs::read_dir(&home)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files, ["settings.json"]);

        std::fs::remove_dir_all(&root).unwrap();
    }

    /// Verbatim stderr of a live run with an unavailable `--model`.
    #[test]
    fn interpret_copilot_jsonl_surfaces_the_stderr_error() {
        let err = interpret_output(
            CliProgram::Copilot,
            b"",
            b"Error: Model \"gpt-6-luna\" from --model flag is not available.\n",
            exit_status(1),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            r#"copilot CLI reported an error: Model "gpt-6-luna" from --model flag is not available."#
        );
    }

    #[tokio::test]
    async fn list_models_rejects_a_program_without_the_arg() {
        let err = list_models(CliProgram::Claude).await.unwrap_err();
        assert!(
            err.to_string().contains("no model-list command"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn find_on_path_locates_a_known_binary() {
        let found = find_on_path("sh").expect("sh should be on PATH");
        assert!(found.ends_with("sh"));
    }

    #[test]
    fn find_on_path_returns_none_for_missing_binary() {
        assert!(find_on_path("definitely-not-a-real-binary-xyz").is_none());
    }

    #[test]
    fn flatten_labels_each_message_by_role() {
        let messages = vec![ChatMessage::system("be terse"), ChatMessage::user("hi")];
        let flat = flatten(&messages);
        assert_eq!(flat, "[system]\nbe terse\n\n[user]\nhi");
    }

    #[test]
    fn build_args_restricts_claude_and_sandboxes_cursor_agent() {
        let claude = CliClient {
            binary: PathBuf::from("claude"),
            program: CliProgram::Claude,
            model: None,
        };
        let args = claude.build_args("prompt");
        assert!(args.contains(&"--restricted".to_string()));
        assert!(args.contains(&"--safe-mode".to_string()));
        assert!(args.contains(&"--strict-mcp-config".to_string()));
        assert!(args.contains(&"--disable-slash-commands".to_string()));
        assert!(args.contains(&"--no-session-persistence".to_string()));
        assert!(args.contains(&"--verbose".to_string()));
        assert!(args.contains(&"--include-partial-messages".to_string()));
        let fmt = args.iter().position(|a| a == "--output-format").unwrap();
        assert_eq!(args[fmt + 1], "stream-json");
        let tools = args.iter().position(|a| a == "--tools").unwrap();
        assert_eq!(args[tools + 1], "");
        let sys = args.iter().position(|a| a == "--system-prompt").unwrap();
        assert_eq!(args[sys + 1], CLAUDE_SYSTEM_PROMPT);
        let settings = args.iter().position(|a| a == "--settings").unwrap();
        assert_eq!(args[settings + 1], CLAUDE_SETTINGS);
        assert!(!args.contains(&"prompt".to_string()));
        assert!(!args.contains(&"--model".to_string()));
        assert!(!args
            .iter()
            .any(|a| a == "--dangerously-skip-permissions" || a == "--bare"));
        assert!(claude
            .env()
            .contains(&("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")));
        assert!(claude.env().contains(&("MAX_THINKING_TOKENS", "0")));

        let cursor = CliClient {
            binary: PathBuf::from("cursor-agent"),
            program: CliProgram::CursorAgent,
            model: None,
        };
        let args = cursor.build_args("prompt");
        assert!(!args.contains(&"--restricted".to_string()));
        assert!(!args.contains(&"--force".to_string()));
        assert!(!args.contains(&"--yolo".to_string()));
        assert_eq!(
            args,
            vec![
                "-p",
                "prompt",
                "--output-format",
                "json",
                "--trust",
                "--sandbox",
                "enabled"
            ]
        );
    }

    /// opencode's argv shares nothing with the other two: a `run` subcommand, `--format`, and the prompt as a trailing positional.
    #[test]
    fn build_args_uses_opencodes_own_shape() {
        let oc = CliClient {
            binary: PathBuf::from("opencode"),
            program: CliProgram::OpenCode,
            model: Some("minimax-coding-plan/MiniMax-M3".to_string()),
        };
        assert_eq!(
            oc.build_args("say hi"),
            vec![
                "run",
                "--format",
                "json",
                "--pure",
                "--model",
                "minimax-coding-plan/MiniMax-M3",
                "say hi",
            ]
        );
    }

    /// `--auto` auto-approves permissions and must never be used, because the prompt carries untrusted transcript text.
    #[test]
    fn build_args_never_auto_approves_opencode() {
        let oc = CliClient {
            binary: PathBuf::from("opencode"),
            program: CliProgram::OpenCode,
            model: None,
        };
        let args = oc.build_args("prompt");
        assert!(!args.contains(&"--auto".to_string()));
        assert!(args.contains(&"--pure".to_string()));
    }

    /// Without this env override opencode offers the model the user's global MCP servers (see `CliClient::env`).
    #[test]
    fn opencode_denies_every_tool_through_the_environment() {
        let oc = CliClient {
            binary: PathBuf::from("opencode"),
            program: CliProgram::OpenCode,
            model: None,
        };
        assert_eq!(oc.env(), &[("OPENCODE_PERMISSION", r#"{"*":"deny"}"#)]);

        for program in [
            CliProgram::CursorAgent,
            CliProgram::Codex,
            CliProgram::Copilot,
            CliProgram::Agy,
        ] {
            let c = CliClient {
                binary: PathBuf::from(program.binary_name()),
                program,
                model: None,
            };
            assert!(c.env().is_empty(), "{program:?} should need no env");
        }
    }

    /// Verbatim head of a live agy 1.6.0 `agy models` stdout. Its "Fetching available models..." line goes to stderr.
    #[test]
    fn parse_model_list_takes_tab_separated_agy_ids() {
        let stdout = "gemini-4-neon-high\tGemini 4 Neon - High\n\
                      gemini-4-neon-low\tGemini 4 Neon (Low)\n\
                      claude-sonnet-5-5-low\tClaude Sonnet 5.5 (Low)\n";
        assert_eq!(
            parse_model_list(stdout),
            vec![
                "gemini-4-neon-high",
                "gemini-4-neon-low",
                "claude-sonnet-5-5-low"
            ]
        );
        assert_eq!(CliProgram::Agy.list_models_args(), Some(&["models"][..]));
    }

    #[test]
    fn build_args_locks_agy_down() {
        let agy = CliClient {
            binary: PathBuf::from("agy"),
            program: CliProgram::Agy,
            model: None,
        };
        let args = agy.build_args("[user]\nhi");
        assert_eq!(args[..2], ["-p", "[user]\nhi"]);
        for pair in [
            ["--output-format", "stream-json"],
            ["--agent", AGY_AGENT_NAME],
            ["--settings", AGY_SETTINGS],
        ] {
            assert!(args.windows(2).any(|w| w == pair), "missing {pair:?}");
        }
        for flag in ["--sandbox", "--disable-slash-commands", "--no-server"] {
            assert!(args.contains(&flag.to_string()), "missing {flag}");
        }
        assert!(!args.iter().any(|a| {
            a == "--dangerously-skip-permissions" || a == "--mode" || a == "--effort"
        }));
        let settings: serde_json::Value = serde_json::from_str(AGY_SETTINGS).unwrap();
        assert_eq!(settings["toolPermission"], "strict");
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert!(deny.iter().any(|v| v == "download_url(*)"));

        let agy = CliClient {
            model: Some("gemini-4-hydrogen-low".to_string()),
            ..agy
        };
        let args = agy.build_args("[user]\nhi");
        assert!(args
            .windows(2)
            .any(|w| w == ["--model", "gemini-4-hydrogen-low"]));
        assert!(!args.contains(&"--effort".to_string()));
    }

    #[test]
    fn write_agy_agent_names_the_agent_agy_is_told_to_run() {
        let scratch = std::env::temp_dir().join(format!("yogurt-agy-agent-test-{}", uuid_v4_ish()));
        std::fs::create_dir_all(&scratch).unwrap();
        write_agy_agent(&scratch).unwrap();
        let file = scratch
            .join(".agents/agents")
            .join(format!("{AGY_AGENT_NAME}.md"));
        let body = std::fs::read_to_string(&file).unwrap();
        std::fs::remove_dir_all(&scratch).unwrap();
        assert!(body.contains(&format!("\nname: {AGY_AGENT_NAME}\n")));
        assert!(body.contains("\nexcludeDefaultComponents: true\n"));
        assert!(body.contains("\ntools: []\n"));
    }

    /// Verbatim from a live agy 1.6.0 `--output-format stream-json` run.
    #[test]
    fn agy_stream_json_emits_live_text_deltas_and_skips_duplicate_result_text() {
        let mut parser = LineParser::new(CliProgram::Agy);
        let lines = [
            r#"{"event":"init","conversation_id":"f8ba","init":{"model":"gemini-4-hydrogen-low","agent":"yogurt-text-only","permission_mode":"strict"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":0,"state":"DONE","step_type":"user_input"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hello"}}"#,
            r#"{"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"agent_response","text_delta":" world\n"}}"#,
            r#"{"event":"result","result":{"conversation_id":"f8ba","status":"SUCCESS","response":"Hello world\n","duration_seconds":3.4,"num_turns":1,"usage":{"input_tokens":426,"output_tokens":49,"thinking_tokens":28,"cache_read_tokens":0,"total_tokens":475}}}"#,
        ];
        let actions: Vec<LineAction> = lines.iter().map(|l| parser.feed_line(l).unwrap()).collect();
        assert_eq!(
            actions,
            vec![
                LineAction::Continue,
                LineAction::Continue,
                LineAction::Delta("Hello".to_string()),
                LineAction::Delta(" world\n".to_string()),
                LineAction::Finish {
                    delta: String::new(),
                    usage: Some(Usage {
                        input_tokens: 426,
                        output_tokens: 49,
                    }),
                },
            ]
        );
    }

    /// Verbatim single-object fallback shape from a live agy 1.6.0 run.
    #[test]
    fn interpret_agy_json_returns_the_response() {
        let stdout = r#"{"conversation_id":"7a22","status":"SUCCESS","response":"pong\n","duration_seconds":4.4,"num_turns":1}"#;
        let text =
            interpret_output(CliProgram::Agy, stdout.as_bytes(), b"", exit_status(0)).unwrap();
        assert_eq!(text, "pong\n");
    }

    /// Trimmed from a live agy 1.6.0 `--output-format stream-json` run with an unknown `--agent`: exit 1, the reason in `result.error`.
    #[test]
    fn interpret_agy_json_surfaces_the_error_even_on_nonzero_exit() {
        let stdout = r#"{"event":"result","result":{"conversation_id":"","status":"ERROR","response":"","error":"unknown agent \"x\" (available: y)","finished_reason":"error"}}"#;
        let err = interpret_output(
            CliProgram::Agy,
            stdout.as_bytes(),
            b"error: unknown agent",
            exit_status(256),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            r#"agy CLI reported an error: unknown agent "x" (available: y)"#
        );
    }

    #[test]
    fn interpret_agy_json_rejects_an_empty_response_and_falls_back_to_stderr_or_status() {
        let stdout = r#"{"event":"result","result":{"status":"SUCCESS","response":"  "}}"#;
        let err =
            interpret_output(CliProgram::Agy, stdout.as_bytes(), b"", exit_status(0)).unwrap_err();
        assert_eq!(err.to_string(), "agy CLI returned no text output");

        // An error status with an empty `error` still names stderr when present.
        let stdout =
            r#"{"event":"result","result":{"status":"CANCELED","response":"","error":""}}"#;
        let err = interpret_output(
            CliProgram::Agy,
            stdout.as_bytes(),
            b"turn timed out",
            exit_status(256),
        )
        .unwrap_err();
        assert_eq!(err.to_string(), "agy CLI reported an error: turn timed out");

        // When stderr is also empty, fall back to the non-SUCCESS status instead of a blank reason.
        let err = interpret_output(CliProgram::Agy, stdout.as_bytes(), b"", exit_status(256))
            .unwrap_err();
        assert!(
            err.to_string().contains("CANCELED"),
            "expected status in error: {err}"
        );

        let err = interpret_output(
            CliProgram::Agy,
            b"",
            b"Error: --settings: bad",
            exit_status(512),
        )
        .unwrap_err();
        assert!(err.to_string().ends_with("Error: --settings: bad"), "{err}");
    }

    #[test]
    fn agy_stream_json_rejects_eof_without_result_even_after_partial_deltas() {
        let mut parser = LineParser::new(CliProgram::Agy);
        assert_eq!(
            parser
                .feed_line(r#"{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"partial"}}"#)
                .unwrap(),
            LineAction::Delta("partial".to_string())
        );
        let err = parser.finish_eof(b"killed", exit_status(9)).unwrap_err();
        assert!(err.to_string().contains("agy CLI exited with"), "{err}");
        assert!(err.to_string().contains("killed"), "{err}");
    }

    /// Verbatim shape of a live `opencode models` run: bare `<provider>/<model>` lines with no label.
    #[test]
    fn parse_model_list_takes_bare_opencode_ids() {
        let stdout = "minimax-coding-plan/MiniMax-M3\n\
                      openrouter/anthropic/claude-sonnet-4.5\n\
                      \n\
                      deepseek/deepseek-v4-pro\n";
        assert_eq!(
            parse_model_list(stdout),
            vec![
                "minimax-coding-plan/MiniMax-M3",
                "openrouter/anthropic/claude-sonnet-4.5",
                "deepseek/deepseek-v4-pro",
            ]
        );
    }

    #[test]
    fn interpret_jsonl_returns_the_text_parts() {
        let stdout = concat!(
            r#"{"type":"step_start","part":{"id":"prt_1","type":"step-start"}}"#,
            "\n",
            r#"{"type":"reasoning","part":{"id":"prt_2","type":"reasoning","text":"thinking out loud"}}"#,
            "\n",
            r#"{"type":"text","part":{"id":"prt_3","type":"text","text":"391"}}"#,
            "\n",
            r#"{"type":"step_finish","part":{"id":"prt_4","type":"step-finish"}}"#,
            "\n",
        );
        let got =
            interpret_output(CliProgram::OpenCode, stdout.as_bytes(), b"", exit_status(0)).unwrap();
        assert_eq!(got, "391");
    }

    /// A failed run exits non-zero having printed a structured error line and nothing on stderr.
    #[test]
    fn interpret_jsonl_surfaces_the_error_event_even_on_nonzero_exit() {
        let stdout = r#"{"type":"error","error":{"name":"UnknownError","data":{"message":"Unexpected server error. Check server logs for details."}}}"#;
        let err =
            match interpret_output(CliProgram::OpenCode, stdout.as_bytes(), b"", exit_status(1)) {
                Err(e) => e,
                Ok(_) => panic!("expected an error"),
            };
        assert_eq!(
            err.to_string(),
            "opencode CLI reported an error: Unexpected server error. Check server logs for details."
        );
    }

    /// A part streamed as successive snapshots must not repeat its prefix: the last snapshot wins and distinct ids still join.
    #[test]
    fn interpret_jsonl_keys_text_by_part_id() {
        let stdout = concat!(
            r#"{"type":"text","part":{"id":"prt_1","type":"text","text":"Hel"}}"#,
            "\n",
            r#"{"type":"text","part":{"id":"prt_1","type":"text","text":"Hello"}}"#,
            "\n",
            r#"{"type":"text","part":{"id":"prt_2","type":"text","text":" world"}}"#,
            "\n",
        );
        let got =
            interpret_output(CliProgram::OpenCode, stdout.as_bytes(), b"", exit_status(0)).unwrap();
        assert_eq!(got, "Hello world");
    }

    #[test]
    fn interpret_jsonl_falls_back_to_exit_status_when_stdout_has_no_events() {
        let err = match interpret_output(
            CliProgram::OpenCode,
            b"",
            b"error: unknown option '--not-a-real-flag'\n",
            exit_status(1),
        ) {
            Err(e) => e,
            Ok(_) => panic!("expected an error"),
        };
        assert!(err.to_string().contains("unknown option"));
        assert!(err.to_string().contains("opencode CLI exited with"));
    }

    #[test]
    fn interpret_jsonl_rejects_a_run_that_produced_no_text() {
        let stdout = r#"{"type":"step_finish","part":{"id":"prt_1","type":"step-finish"}}"#;
        let err =
            match interpret_output(CliProgram::OpenCode, stdout.as_bytes(), b"", exit_status(0)) {
                Err(e) => e,
                Ok(_) => panic!("expected an error"),
            };
        assert!(err.to_string().contains("no text output"), "{err}");
    }

    #[test]
    fn build_args_appends_model_when_set() {
        let claude = CliClient {
            binary: PathBuf::from("claude"),
            program: CliProgram::Claude,
            model: Some("haiku".to_string()),
        };
        let args = claude.build_args("prompt");
        let model_idx = args.iter().position(|a| a == "--model").unwrap();
        assert_eq!(args[model_idx + 1], "haiku");
    }

    #[test]
    fn cli_result_parses_success_and_error_shapes() {
        let ok: CliResult = serde_json::from_str(r#"{"is_error":false,"result":"hi"}"#).unwrap();
        assert_eq!(ok.is_error, Some(false));
        assert_eq!(ok.result.as_deref(), Some("hi"));

        let err: CliResult =
            serde_json::from_str(r#"{"is_error":true,"result":"not logged in"}"#).unwrap();
        assert_eq!(err.is_error, Some(true));
        assert_eq!(err.result.as_deref(), Some("not logged in"));
    }

    /// `CliClient::stream` finishes generating before it yields, so a model that thinks for ~90 s must come back as a slow success, not a 60 s timeout.
    #[test]
    fn cli_budgets_for_generation_not_a_handshake() {
        let claude = CliClient {
            binary: PathBuf::from("claude"),
            program: CliProgram::Claude,
            model: Some("haiku".to_string()),
        };
        let budget = claude.response_timeout();
        assert!(
            budget > crate::HTTP_TIMEOUT,
            "CLI budget {budget:?} must exceed the HTTP handshake budget {:?}",
            crate::HTTP_TIMEOUT,
        );
        // The observed 94 s haiku run is the floor this has to clear.
        assert!(
            budget >= Duration::from_secs(180),
            "CLI budget {budget:?} is under the measured 94 s worst case",
        );
        // The inner subprocess guard must not fire before the caller gives up.
        assert!(
            CLI_TIMEOUT >= budget,
            "subprocess guard {CLI_TIMEOUT:?} must not preempt the caller's {budget:?}",
        );
    }

    /// The HTTP adapter keeps the tighter budget because `stream()` resolves at the response headers.
    #[test]
    fn http_keeps_the_handshake_budget() {
        let http = crate::OpenAiCompatClient::new(
            "https://example.test/v1".to_string(),
            "k".to_string(),
            "m".to_string(),
        );
        assert_eq!(http.response_timeout(), crate::HTTP_TIMEOUT);
    }

    #[test]
    fn model_name_is_prefixed_by_cli() {
        let claude = CliClient {
            binary: PathBuf::from("claude"),
            program: CliProgram::Claude,
            model: None,
        };
        assert_eq!(claude.model_name(), "cli:claude");
    }

    #[test]
    fn model_name_includes_the_model_override_when_set() {
        let claude = CliClient {
            binary: PathBuf::from("claude"),
            program: CliProgram::Claude,
            model: Some("haiku".to_string()),
        };
        assert_eq!(claude.model_name(), "cli:claude:haiku");
    }

    use std::os::unix::process::ExitStatusExt;

    fn exit_status(code: i32) -> std::process::ExitStatus {
        std::process::ExitStatus::from_raw(code)
    }

    /// A clean exit whose `result` is empty is still a failure.
    #[test]
    fn interpret_output_rejects_an_empty_result() {
        let stdout = r#"{"is_error":false,"result":"  \n"}"#;
        let err = match interpret_output(CliProgram::Claude, stdout.as_bytes(), b"", exit_status(0))
        {
            Err(e) => e,
            Ok(s) => panic!("expected an error, got {s:?}"),
        };
        assert_eq!(err.to_string(), "claude CLI returned no text output");
    }

    #[test]
    fn interpret_output_surfaces_the_json_error_even_on_nonzero_exit() {
        let stdout = r#"{"is_error":true,"result":"Not logged in · Please run /login"}"#;
        let err = match interpret_output(CliProgram::Claude, stdout.as_bytes(), b"", exit_status(1))
        {
            Err(e) => e,
            Ok(_) => panic!("expected an error"),
        };
        assert_eq!(
            err.to_string(),
            "claude CLI reported an error: Not logged in · Please run /login"
        );
    }

    #[test]
    fn interpret_output_returns_the_result_on_success() {
        let stdout = br#"{"is_error":false,"result":"PONG"}"#;
        let got = interpret_output(CliProgram::Claude, stdout, b"", exit_status(0)).unwrap();
        assert_eq!(got, "PONG");
    }

    #[test]
    fn interpret_output_falls_back_to_exit_status_when_stdout_is_not_json() {
        // A crash before the CLI's own output formatting has no JSON to parse, so stderr and exit status are used.
        let err = match interpret_output(
            CliProgram::Claude,
            b"",
            b"error: unknown option '--not-a-real-flag'\n",
            exit_status(1),
        ) {
            Err(e) => e,
            Ok(_) => panic!("expected an error"),
        };
        assert!(err.to_string().contains("unknown option"));
        assert!(err.to_string().contains("claude CLI exited with"));
    }

    #[test]
    fn cli_program_parse_round_trips_binary_name() {
        for program in CliProgram::ALL {
            assert_eq!(CliProgram::parse(program.binary_name()), Some(*program));
        }
        assert_eq!(CliProgram::parse("gpt-4o"), None);
        assert_eq!(CliProgram::parse(""), None);
    }

    #[test]
    fn locate_finds_a_program_actually_on_path() {
        if let Some(binary) = find_on_path(CliProgram::Claude.binary_name()) {
            let client = CliClient::locate(CliProgram::Claude, None).expect("claude is on PATH");
            assert_eq!(client.binary, binary);
            assert_eq!(client.program(), CliProgram::Claude);
        }
    }

    #[test]
    fn locate_names_the_program_when_not_found() {
        // Only meaningful when cursor-agent is not installed.
        if find_on_path(CliProgram::CursorAgent.binary_name()).is_none() {
            // `CliClient` isn't `Debug`, so `unwrap_err` won't compile.
            match CliClient::locate(CliProgram::CursorAgent, None) {
                Err(e) => assert!(e.to_string().contains("cursor-agent")),
                Ok(_) => panic!("expected an error when cursor-agent isn't on PATH"),
            }
        }
    }

    #[test]
    fn claude_stream_json_emits_live_text_deltas_and_skips_duplicate_result_text() {
        let mut parser = LineParser::new(CliProgram::Claude);
        let lines = [
            r#"{"type":"system","subtype":"init","tools":[]}"#,
            r#"{"type":"stream_event","event":{"type":"message_start"}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"hidden"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello"}}}"#,
            r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":" world"}}}"#,
            r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Hello world"}]}}"#,
            r#"{"type":"result","is_error":false,"result":"Hello world","usage":{"input_tokens":2,"cache_creation_input_tokens":500,"cache_read_input_tokens":100,"output_tokens":12}}"#,
        ];
        let actions: Vec<LineAction> = lines.iter().map(|l| parser.feed_line(l).unwrap()).collect();
        assert_eq!(
            actions,
            vec![
                LineAction::Continue,
                LineAction::Continue,
                LineAction::Continue,
                LineAction::Delta("Hello".to_string()),
                LineAction::Delta(" world".to_string()),
                LineAction::Continue,
                LineAction::Finish {
                    delta: String::new(),
                    usage: Some(Usage {
                        input_tokens: 602,
                        output_tokens: 12,
                    }),
                },
            ]
        );
    }

    #[test]
    fn claude_stream_json_falls_back_to_result_text_when_no_deltas_streamed() {
        let mut parser = LineParser::new(CliProgram::Claude);
        assert_eq!(
            parser
                .feed_line(r#"{"type":"system","subtype":"init"}"#)
                .unwrap(),
            LineAction::Continue
        );
        assert_eq!(
            parser
                .feed_line(r#"{"type":"result","is_error":false,"result":"PONG","usage":{"input_tokens":10,"output_tokens":1}}"#)
                .unwrap(),
            LineAction::Finish {
                delta: "PONG".to_string(),
                usage: Some(Usage {
                    input_tokens: 10,
                    output_tokens: 1,
                }),
            }
        );
    }

    #[test]
    fn claude_stream_json_surfaces_error_result_verbatim() {
        let mut parser = LineParser::new(CliProgram::Claude);
        assert_eq!(
            parser
                .feed_line(r#"{"type":"system","subtype":"init"}"#)
                .unwrap(),
            LineAction::Continue
        );
        assert_eq!(
            parser
                .feed_line(
                    r#"{"type":"assistant","message":{"content":[{"type":"text","text":"bad"}]}}"#
                )
                .unwrap(),
            LineAction::Continue
        );
        let err = parser
            .feed_line(r#"{"type":"result","is_error":true,"result":"There's an issue with the selected model"}"#)
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "claude CLI reported an error: There's an issue with the selected model"
        );
    }

    #[test]
    fn claude_stream_json_rejects_eof_without_result_even_after_partial_deltas() {
        let mut parser = LineParser::new(CliProgram::Claude);
        assert_eq!(
            parser
                .feed_line(r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"partial"}}}"#)
                .unwrap(),
            LineAction::Delta("partial".to_string())
        );
        let err = parser.finish_eof(b"killed", exit_status(9)).unwrap_err();
        assert!(err.to_string().contains("claude CLI exited with"), "{err}");
        assert!(err.to_string().contains("killed"), "{err}");
    }

    #[test]
    fn claude_stream_json_rejects_whitespace_only_deltas_and_result() {
        let mut parser = LineParser::new(CliProgram::Claude);
        assert_eq!(
            parser
                .feed_line(r#"{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"   "}}}"#)
                .unwrap(),
            LineAction::Delta("   ".to_string())
        );
        let err = parser
            .feed_line(r#"{"type":"result","is_error":false,"result":"   "}"#)
            .unwrap_err();
        assert_eq!(err.to_string(), "claude CLI returned no text output");
    }

    #[test]
    fn opencode_stream_emits_only_newly_appended_snapshot_suffixes() {
        let mut parser = LineParser::new(CliProgram::OpenCode);
        assert_eq!(
            parser
                .feed_line(r#"{"type":"text","part":{"id":"prt_1","text":"Hel"}}"#)
                .unwrap(),
            LineAction::Delta("Hel".to_string())
        );
        assert_eq!(
            parser
                .feed_line(r#"{"type":"text","part":{"id":"prt_1","text":"Hello"}}"#)
                .unwrap(),
            LineAction::Delta("lo".to_string())
        );
        assert_eq!(
            parser
                .feed_line(r#"{"type":"text","part":{"id":"prt_1","text":"Hello"}}"#)
                .unwrap(),
            LineAction::Continue
        );
        assert_eq!(
            parser
                .feed_line(r#"{"type":"reasoning","part":{"id":"prt_r","text":"thinking"}}"#)
                .unwrap(),
            LineAction::Continue
        );
        assert_eq!(
            parser
                .feed_line(r#"{"type":"text","part":{"id":"prt_2","text":" world"}}"#)
                .unwrap(),
            LineAction::Delta(" world".to_string())
        );
        assert_eq!(parser.finish_eof(b"", exit_status(0)).unwrap(), None);
    }

    #[test]
    fn codex_turn_completed_reports_usage() {
        let mut parser = LineParser::new(CliProgram::Codex);
        assert_eq!(
            parser
                .feed_line(
                    r#"{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"391"}}"#
                )
                .unwrap(),
            LineAction::Continue
        );
        assert_eq!(
            parser
                .feed_line(
                    r#"{"type":"turn.completed","usage":{"input_tokens":22947,"output_tokens":104}}"#
                )
                .unwrap(),
            LineAction::Finish {
                delta: "391".to_string(),
                usage: Some(Usage {
                    input_tokens: 22947,
                    output_tokens: 104,
                }),
            }
        );
    }

    fn write_mock_script(body: &str) -> (ScratchDir, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = ScratchDir::create().unwrap();
        let script = dir.path().join("mock-cli.sh");
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        let mut perms = std::fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).unwrap();
        (dir, script)
    }

    #[tokio::test]
    async fn stream_yields_claude_deltas_before_process_exits_and_skips_teardown_wait() {
        let dir = ScratchDir::create().unwrap();
        let gate = dir.path().join("release-second");
        let script_body = format!(
            r#"
printf '%s\n' '{{"type":"system","subtype":"init"}}'
printf '%s\n' '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":"First"}}}}}}'
while [ ! -f "{gate}" ]; do sleep 0.02; done
printf '%s\n' '{{"type":"stream_event","event":{{"type":"content_block_delta","delta":{{"type":"text_delta","text":" second"}}}}}}'
printf '%s\n' '{{"type":"result","is_error":false,"result":"First second","usage":{{"input_tokens":10,"cache_read_input_tokens":5,"output_tokens":2}}}}'
sleep 30
"#,
            gate = gate.display()
        );
        let (_script_dir, script) = write_mock_script(&script_body);
        let client = CliClient {
            binary: script,
            program: CliProgram::Claude,
            model: None,
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user("hi")],
            stream: true,
        };
        let mut stream = client.stream(req).await.unwrap();

        // The script blocks on `gate` after printing "First", so receiving it proves real-time streaming.
        let first = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("first delta must arrive while the child is still running")
            .unwrap()
            .unwrap();
        assert_eq!(first.delta, "First");
        assert!(!first.done);

        std::fs::write(&gate, b"go").unwrap();

        let second = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("second delta timed out")
            .unwrap()
            .unwrap();
        assert_eq!(second.delta, " second");
        assert!(!second.done);

        // The script sleeps 30 s after printing `result`, so finishing here proves teardown wait is skipped.
        let terminal = tokio::time::timeout(Duration::from_secs(5), stream.next())
            .await
            .expect("stream waited for subprocess teardown instead of finishing on result")
            .unwrap()
            .unwrap();
        assert!(terminal.delta.is_empty());
        assert!(terminal.done);
        assert_eq!(
            terminal.usage,
            Some(Usage {
                input_tokens: 15,
                output_tokens: 2,
            })
        );
    }

    #[tokio::test]
    async fn dropping_a_stream_early_kills_the_child_and_removes_scratch_dir() {
        let (_dir, script) = write_mock_script(
            r#"
cwd="$(pwd)"
printf '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"%s"}}}\n' "$cwd"
sleep 30
"#,
        );
        let client = CliClient {
            binary: script,
            program: CliProgram::Claude,
            model: None,
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user("hi")],
            stream: true,
        };
        let mut stream = client.stream(req).await.unwrap();
        let first = stream.next().await.unwrap().unwrap();
        let scratch_dir = PathBuf::from(&first.delta);
        assert!(
            scratch_dir.is_dir(),
            "scratch dir should exist while streaming"
        );

        drop(stream);
        assert!(
            !scratch_dir.exists(),
            "scratch dir {} must be removed on stream drop",
            scratch_dir.display()
        );
    }

    #[tokio::test]
    async fn complete_collects_streamed_claude_output_and_usage() {
        let (_dir, script) = write_mock_script(
            r#"
printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":"Hello"}}}'
printf '%s\n' '{"type":"stream_event","event":{"type":"content_block_delta","delta":{"type":"text_delta","text":" world"}}}'
printf '%s\n' '{"type":"result","is_error":false,"result":"Hello world","usage":{"input_tokens":12,"cache_creation_input_tokens":3,"output_tokens":2}}'
sleep 30
"#,
        );
        let client = CliClient {
            binary: script,
            program: CliProgram::Claude,
            model: Some("sonnet".to_string()),
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user("hi")],
            stream: false,
        };
        let resp = tokio::time::timeout(Duration::from_secs(5), client.complete(req))
            .await
            .expect("complete waited for subprocess teardown instead of finishing on result")
            .unwrap();
        assert_eq!(resp.content, "Hello world");
        assert_eq!(resp.model, "cli:claude:sonnet");
        assert_eq!(
            resp.usage,
            Some(Usage {
                input_tokens: 15,
                output_tokens: 2,
            })
        );
    }

    #[tokio::test]
    async fn complete_writes_agy_agent_and_collects_streamed_output_and_usage() {
        let (_dir, script) = write_mock_script(
            r#"
if [ ! -f ".agents/agents/yogurt-text-only.md" ]; then
  printf '%s\n' '{"event":"result","result":{"status":"ERROR","response":"","error":"missing agent file"}}'
  exit 1
fi
printf '%s\n' '{"event":"init","conversation_id":"c1","init":{"agent":"yogurt-text-only","permission_mode":"strict"}}'
printf '%s\n' '{"event":"step_update","step_update":{"step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"Hello"}}'
printf '%s\n' '{"event":"step_update","step_update":{"step_index":1,"state":"DONE","step_type":"agent_response","text_delta":" agy"}}'
printf '%s\n' '{"event":"result","result":{"status":"SUCCESS","response":"Hello agy","usage":{"input_tokens":420,"output_tokens":12}}}'
sleep 30
"#,
        );
        let client = CliClient {
            binary: script,
            program: CliProgram::Agy,
            model: Some("gemini-4-hydrogen-low".to_string()),
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user("hi")],
            stream: false,
        };
        let resp = tokio::time::timeout(Duration::from_secs(5), client.complete(req))
            .await
            .expect("complete waited for subprocess teardown instead of finishing on result")
            .unwrap();
        assert_eq!(resp.content, "Hello agy");
        assert_eq!(resp.model, "cli:agy:gemini-4-hydrogen-low");
        assert_eq!(
            resp.usage,
            Some(Usage {
                input_tokens: 420,
                output_tokens: 12,
            })
        );
    }

    #[tokio::test]
    async fn claude_pipes_large_chat_prompt_over_stdin_without_writing_to_disk() {
        let (_dir, script) = write_mock_script(
            r#"
sys_prompt=""
saw_sys_file="no"
while [ $# -gt 0 ]; do
  if [ "$1" = "--system-prompt-file" ]; then
    saw_sys_file="yes"
    shift 2
    continue
  fi
  if [ "$1" = "--system-prompt" ]; then
    sys_prompt="$2"
    shift 2
    continue
  fi
  shift
done
files=$(find . -mindepth 1 | wc -l | tr -d ' ')
dir_mode=$(stat -f '%Lp' "$(pwd)")
bytes=$(wc -c | tr -d ' ')
printf '{"type":"result","is_error":false,"result":"stdin=%s files=%s dir=%s sys_file=%s sys=%s"}\n' "$bytes" "$files" "$dir_mode" "$saw_sys_file" "$sys_prompt"
"#,
        );
        let client = CliClient {
            binary: script,
            program: CliProgram::Claude,
            model: None,
        };
        // Mirrors Chat: trusted instructions + full meeting transcript (>128 KiB to exceed the OS pipe buffer).
        let transcript = format!("TRANSCRIPT SO FAR:\n{}", "x".repeat(160 * 1024));
        let messages = vec![
            ChatMessage::system("You are watching a meeting."),
            ChatMessage::system(&transcript),
            ChatMessage::user("What did we decide?"),
        ];
        let expected_stdin = flatten(&messages).len();
        let req = ChatRequest {
            messages,
            stream: false,
        };
        let resp = tokio::time::timeout(Duration::from_secs(5), client.complete(req))
            .await
            .expect("stdin write must not deadlock on large prompt")
            .unwrap();
        assert_eq!(
            resp.content,
            format!(
                "stdin={expected_stdin} files=0 dir=700 sys_file=no sys={CLAUDE_SYSTEM_PROMPT}"
            )
        );
    }

    #[tokio::test]
    async fn claude_rejects_a_success_result_when_stdin_was_only_partially_read() {
        let (_dir, script) = write_mock_script(
            r#"
dd bs=64 count=1 >/dev/null 2>&1
exec <&-
printf '{"type":"result","is_error":false,"result":"partial summary"}\n'
"#,
        );
        let client = CliClient {
            binary: script,
            program: CliProgram::Claude,
            model: None,
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user("x".repeat(160 * 1024))],
            stream: false,
        };
        let err = tokio::time::timeout(Duration::from_secs(5), client.complete(req))
            .await
            .expect("must not hang on truncated stdin read")
            .unwrap_err();
        assert!(
            err.to_string().contains("failed to write prompt")
                || err.to_string().contains("before reading the full prompt"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn claude_rejects_a_success_result_when_child_answers_while_stdin_is_stalled() {
        let (_dir, script) = write_mock_script(
            r#"
dd bs=64 count=1 >/dev/null 2>&1
printf '{"type":"result","is_error":false,"result":"partial summary"}\n'
sleep 30
"#,
        );
        let client = CliClient {
            binary: script,
            program: CliProgram::Claude,
            model: None,
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user("x".repeat(160 * 1024))],
            stream: false,
        };
        let err = tokio::time::timeout(Duration::from_secs(5), client.complete(req))
            .await
            .expect("must not wait for stalled child")
            .unwrap_err();
        assert!(
            err.to_string().contains("before reading the full prompt")
                || err.to_string().contains("failed to write prompt"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn claude_preserves_cli_error_when_child_fails_before_reading_stdin() {
        let (_dir, script) = write_mock_script(
            r#"
exec <&-
printf '{"type":"result","is_error":true,"result":"Not logged in"}\n'
exit 1
"#,
        );
        let client = CliClient {
            binary: script,
            program: CliProgram::Claude,
            model: None,
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user("x".repeat(160 * 1024))],
            stream: false,
        };
        let err = tokio::time::timeout(Duration::from_secs(5), client.complete(req))
            .await
            .expect("error must return promptly")
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "claude CLI reported an error: Not logged in"
        );
    }

    #[tokio::test]
    async fn codex_rejects_a_success_result_when_stdin_was_only_partially_read() {
        let (_dir, script) = write_mock_script(
            r#"
dd bs=64 count=1 >/dev/null 2>&1
exec <&-
printf '{"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"partial"}}\n'
printf '{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":1}}\n'
"#,
        );
        let client = CliClient {
            binary: script,
            program: CliProgram::Codex,
            model: None,
        };
        let req = ChatRequest {
            messages: vec![ChatMessage::user("x".repeat(160 * 1024))],
            stream: false,
        };
        let err = tokio::time::timeout(Duration::from_secs(5), client.complete(req))
            .await
            .expect("must not hang on truncated codex stdin read")
            .unwrap_err();
        assert!(
            err.to_string().contains("failed to write prompt")
                || err.to_string().contains("before reading the full prompt"),
            "unexpected error: {err}"
        );
    }

    #[tokio::test]
    async fn codex_pipes_prompt_over_stdin_with_trailing_dash() {
        let (_dir, script) = write_mock_script(
            r#"
last=""
for arg in "$@"; do
  last="$arg"
done
bytes=$(wc -c | tr -d ' ')
printf '{"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"last=%s stdin=%s"}}\n' "$last" "$bytes"
printf '{"type":"turn.completed","usage":{"input_tokens":10,"output_tokens":5}}\n'
"#,
        );
        let client = CliClient {
            binary: script,
            program: CliProgram::Codex,
            model: None,
        };
        let prompt = "y".repeat(160 * 1024);
        let req = ChatRequest {
            messages: vec![ChatMessage::user(&prompt)],
            stream: false,
        };
        let resp = tokio::time::timeout(Duration::from_secs(5), client.complete(req))
            .await
            .expect("codex stdin write must not deadlock on large prompt")
            .unwrap();
        let expected_stdin = format!("[user]\n{prompt}").len();
        assert_eq!(resp.content, format!("last=- stdin={expected_stdin}"));
    }
}
