//! Config loader. Reads a TOML file and resolves the API key from an env var.

use anyhow::{anyhow, Context, Result};
use serde::Deserialize;
use std::path::Path;
use std::sync::Arc;

use crate::llm::{openai::OpenAiCompatProvider, LlmProvider};
use crate::mcp::McpServerConfig;

#[derive(Debug, Deserialize)]
pub struct Config {
    pub llm: LlmConfig,
    #[serde(default)]
    pub agent: AgentConfig,
    #[serde(default)]
    pub mcp: McpConfig,
    #[serde(default)]
    pub channels: ChannelsConfig,
}

#[derive(Debug, Default, Deserialize)]
pub struct ChannelsConfig {
    pub telegram: Option<TelegramConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TelegramConfig {
    /// Env var holding the Telegram Bot API token (`TELEGRAM_BOT_TOKEN` recommended).
    pub bot_token_env: Option<String>,
    /// Or hardcoded (not recommended).
    pub bot_token: Option<String>,
    /// Telegram user IDs allowed to DM the bot. Empty = reject everyone (safe
    /// default — explicit allowlist is required to use Telegram).
    #[serde(default)]
    pub allowed_users: Vec<String>,
}

impl TelegramConfig {
    pub fn resolve_token(&self) -> Result<String> {
        if let Some(env_var) = &self.bot_token_env {
            return std::env::var(env_var)
                .with_context(|| format!("env var {} not set", env_var));
        }
        self.bot_token
            .clone()
            .ok_or_else(|| anyhow!("channels.telegram: bot_token_env or bot_token required"))
    }
}

#[derive(Debug, Deserialize, Clone)]
pub struct LlmConfig {
    pub provider: String,
    pub base_url: String,
    pub model: String,
    pub api_key_env: Option<String>,
    pub api_key: Option<String>,
}

impl LlmConfig {
    pub fn resolve_api_key(&self) -> Result<String> {
        if let Some(env_var) = &self.api_key_env {
            return std::env::var(env_var)
                .with_context(|| format!("env var {} not set", env_var));
        }
        self.api_key
            .clone()
            .ok_or_else(|| anyhow!("config: api_key_env or api_key required"))
    }

    pub fn build_provider(&self) -> Result<Arc<dyn LlmProvider>> {
        let key = self.resolve_api_key()?;
        match self.provider.as_str() {
            "openai" => Ok(Arc::new(OpenAiCompatProvider::new(
                self.base_url.clone(),
                key,
                self.model.clone(),
            ))),
            "anthropic" => Err(anyhow!("provider 'anthropic' not implemented yet")),
            "ollama" => Err(anyhow!(
                "provider 'ollama' not implemented yet \
                 (use 'openai' with base_url=http://localhost:11434/v1)"
            )),
            other => Err(anyhow!("unknown provider: {}", other)),
        }
    }
}

/// Default soft token budget for the composed system prompt. Kept small
/// because Folkbot often runs on small/local models with short contexts.
pub const DEFAULT_SYSTEM_PROMPT_BUDGET_TOKENS: usize = 2000;

#[derive(Debug, Deserialize)]
#[serde(default)]
pub struct AgentConfig {
    pub system_prompt: Option<String>,
    /// Soft token budget for the composed system prompt (identity, facts,
    /// summaries, room context). Optional sections are dropped by priority
    /// when it would be exceeded; mandatory context — the base prompt,
    /// speaker identity and H facts — is kept even over budget.
    /// Default 2000. Must be greater than 0.
    pub system_prompt_budget_tokens: usize,
    /// Limits on tool use within a single user turn.
    pub tool_loop: ToolLoopConfig,
    /// Optional separate model used only for summarization (cheap model
    /// recommended). Falls back to `[llm]` when omitted.
    pub summarizer: Option<LlmConfig>,
    pub compressor: CompressorConfig,
    /// Local timezone offset in seconds. Defaults to +28800 (Asia/Hong_Kong)
    /// when omitted, matching v1.2 behaviour. Used by `fmt_ts` and the
    /// daily-summary boundary calculation. Applied at startup; restart to
    /// change.
    pub timezone_offset_secs: Option<i64>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            system_prompt: None,
            system_prompt_budget_tokens: DEFAULT_SYSTEM_PROMPT_BUDGET_TOKENS,
            tool_loop: ToolLoopConfig::default(),
            summarizer: None,
            compressor: CompressorConfig::default(),
            timezone_offset_secs: None,
        }
    }
}

impl AgentConfig {
    pub fn tz_offset(&self) -> i64 {
        self.timezone_offset_secs
            .unwrap_or(crate::util::DEFAULT_TZ_OFFSET_SECS)
    }

    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            self.system_prompt_budget_tokens > 0,
            "agent.system_prompt_budget_tokens must be greater than 0"
        );
        self.tool_loop.validate()
    }
}

/// Per-turn limits on tool use. A "round" is one model response that asks
/// for tools; a "call" is one tool invocation (a round may batch several).
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ToolLoopConfig {
    /// Maximum model rounds that may request tools. Default 6.
    pub max_rounds: usize,
    /// Maximum tool invocations in one turn, including failed ones. Default 24.
    pub max_calls: usize,
    /// Stop retrying after this many identical failures of the same tool
    /// with the same arguments. Default 2.
    pub max_identical_failures: usize,
}

impl Default for ToolLoopConfig {
    fn default() -> Self {
        Self {
            max_rounds: 6,
            max_calls: 24,
            max_identical_failures: 2,
        }
    }
}

impl ToolLoopConfig {
    pub fn validate(&self) -> Result<()> {
        anyhow::ensure!(
            (1..=64).contains(&self.max_rounds),
            "agent.tool_loop.max_rounds must be between 1 and 64"
        );
        anyhow::ensure!(
            (1..=256).contains(&self.max_calls),
            "agent.tool_loop.max_calls must be between 1 and 256"
        );
        anyhow::ensure!(
            (1..=8).contains(&self.max_identical_failures),
            "agent.tool_loop.max_identical_failures must be between 1 and 8"
        );
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
pub struct CompressorConfig {
    /// How often the background tokio task wakes up and runs the daily +
    /// cascade compressor. `0` disables the task entirely.
    /// Default: 3600 (1 hour).
    #[serde(default = "default_compressor_interval")]
    pub interval_seconds: u64,
}

impl Default for CompressorConfig {
    fn default() -> Self {
        Self { interval_seconds: default_compressor_interval() }
    }
}

fn default_compressor_interval() -> u64 {
    1800
}

#[derive(Debug, Default, Deserialize)]
pub struct McpConfig {
    #[serde(default, rename = "servers")]
    pub servers: Vec<McpServerConfig>,
}

impl Config {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("read config {}", path.display()))?;
        let cfg: Self = toml::from_str(&raw)
            .with_context(|| format!("parse config {}", path.display()))?;
        cfg.agent
            .validate()
            .with_context(|| format!("invalid [agent] settings in {}", path.display()))?;
        Ok(cfg)
    }

    /// Build the (main_llm, summarizer_llm) pair. `summarizer_llm` falls
    /// back to `main_llm` if `[agent.summarizer]` is not in config.
    pub fn build_llms(&self) -> Result<(Arc<dyn LlmProvider>, Arc<dyn LlmProvider>)> {
        let main = self.llm.build_provider()?;
        let summarizer = match &self.agent.summarizer {
            Some(s) => s.build_provider()?,
            None => main.clone(),
        };
        Ok((main, summarizer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LLM: &str = "[llm]\nprovider = \"openai\"\nbase_url = \"http://localhost:11434/v1\"\nmodel = \"synthetic\"\n";

    fn parse(extra: &str) -> Result<Config> {
        let cfg: Config = toml::from_str(&format!("{LLM}{extra}"))?;
        cfg.agent.validate()?;
        Ok(cfg)
    }

    #[test]
    fn agent_defaults_match_previous_behaviour() {
        let cfg = parse("").unwrap();
        assert_eq!(cfg.agent.system_prompt_budget_tokens, 2000);
        assert_eq!(cfg.agent.tool_loop.max_rounds, 6);
        assert_eq!(cfg.agent.tool_loop.max_calls, 24);
        assert_eq!(cfg.agent.tool_loop.max_identical_failures, 2);
        assert_eq!(cfg.agent.compressor.interval_seconds, 1800);
    }

    #[test]
    fn partial_agent_sections_keep_the_other_defaults() {
        let cfg = parse("[agent]\nsystem_prompt = \"hi\"\n\n[agent.tool_loop]\nmax_rounds = 10\n")
            .unwrap();
        assert_eq!(cfg.agent.system_prompt.as_deref(), Some("hi"));
        assert_eq!(cfg.agent.system_prompt_budget_tokens, 2000);
        assert_eq!(cfg.agent.tool_loop.max_rounds, 10);
        assert_eq!(cfg.agent.tool_loop.max_calls, 24);
        let budget = parse("[agent]\nsystem_prompt_budget_tokens = 8000\n").unwrap();
        assert_eq!(budget.agent.system_prompt_budget_tokens, 8000);
    }

    #[test]
    fn invalid_budgets_are_rejected() {
        for bad in [
            "[agent]\nsystem_prompt_budget_tokens = 0\n",
            "[agent.tool_loop]\nmax_rounds = 0\n",
            "[agent.tool_loop]\nmax_rounds = 65\n",
            "[agent.tool_loop]\nmax_calls = 0\n",
            "[agent.tool_loop]\nmax_calls = 257\n",
            "[agent.tool_loop]\nmax_identical_failures = 0\n",
            "[agent.tool_loop]\nmax_identical_failures = 9\n",
        ] {
            assert!(parse(bad).is_err(), "should reject: {bad}");
        }
    }

    #[test]
    fn misspelled_tool_loop_keys_are_rejected() {
        assert!(parse("[agent.tool_loop]\nmax_round = 3\n").is_err());
    }

    #[test]
    fn load_validates_agent_settings() {
        let dir = std::env::temp_dir().join(format!("folkbot-config-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("folkbot.toml");
        std::fs::write(
            &path,
            format!("{LLM}[agent]\nsystem_prompt_budget_tokens = 0\n"),
        )
        .unwrap();
        let err = Config::load(&path).unwrap_err();
        assert!(format!("{err:#}").contains("system_prompt_budget_tokens"));
        std::fs::write(&path, LLM).unwrap();
        assert!(Config::load(&path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
