use crate::{
    anthropic::AnthropicProvider, claude_code::{self, ClaudeCodeProvider}, gemini::GeminiProvider, ollama::OllamaProvider,
    openai::OpenAiProvider, DynProvider,
};
use std::collections::HashMap;
use std::sync::Arc;

pub struct ProviderRegistry {
    providers: HashMap<String, DynProvider>,
}

impl ProviderRegistry {
    pub fn with_defaults() -> Self {
        let mut map: HashMap<String, DynProvider> = HashMap::new();
        let anth: DynProvider = Arc::new(AnthropicProvider::from_env());
        let gem: DynProvider = Arc::new(GeminiProvider::from_env());
        let oll: DynProvider = Arc::new(OllamaProvider::from_env());
        let oai: DynProvider = Arc::new(OpenAiProvider::from_env());
        let code: DynProvider = Arc::new(ClaudeCodeProvider::default());
        map.insert(code.name().into(), code);
        map.insert(anth.name().into(), anth);
        map.insert(gem.name().into(), gem);
        map.insert(oll.name().into(), oll);
        map.insert(oai.name().into(), oai);
        Self { providers: map }
    }

    pub fn get(&self, name: &str) -> Option<DynProvider> {
        self.providers.get(name).cloned()
    }

    /// Who does the planning: the one asked for, or the first at hand when
    /// nobody was. Claude without an API key goes through the user's Claude
    /// Code, if they have it.
    pub async fn planner(&self, name: &str) -> anyhow::Result<DynProvider> {
        if name.is_empty() {
            for n in ["anthropic", claude_code::NAME, "openai", "gemini"] {
                if let Some(p) = self.get(n) {
                    if p.available().await { return Ok(p); }
                }
            }
        }
        let name = if name.is_empty() { "anthropic" } else { name };
        let asked = self.get(name).ok_or_else(|| anyhow::anyhow!("unknown provider '{name}'"))?;
        if asked.available().await { return Ok(asked); }
        if name == "anthropic" {
            if let Some(code) = self.get(claude_code::NAME) {
                if code.available().await { return Ok(code); }
            }
            anyhow::bail!(
                "To plan with Claude, install Claude Code and sign in with your Claude plan \
                 (claude.com/claude-code), or add an Anthropic API key in Settings."
            );
        }
        // Its own error says what is missing.
        Ok(asked)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&String, &DynProvider)> {
        self.providers.iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ChatRequest, ChatStream, Provider};

    struct Fake(&'static str, bool);

    #[async_trait::async_trait]
    impl Provider for Fake {
        fn name(&self) -> &'static str { self.0 }
        fn default_models(&self) -> Vec<String> { Vec::new() }
        async fn available(&self) -> bool { self.1 }
        async fn chat(&self, _: ChatRequest) -> anyhow::Result<ChatStream> { anyhow::bail!("not asked here") }
    }

    /// Who plans when `asked` for, with only `there` at hand.
    async fn planner(asked: &str, there: &[&str]) -> anyhow::Result<&'static str> {
        let providers = ["anthropic", "claude-code", "openai", "gemini"].into_iter()
            .map(|n| (n.to_string(), Arc::new(Fake(n, there.contains(&n))) as DynProvider))
            .collect();
        Ok(ProviderRegistry { providers }.planner(asked).await?.name())
    }

    #[tokio::test]
    async fn a_claude_plan_is_enough_to_plan() {
        assert_eq!(planner("", &["claude-code"]).await.unwrap(), "claude-code");
        assert_eq!(planner("anthropic", &["claude-code"]).await.unwrap(), "claude-code");
        assert_eq!(planner("", &["anthropic", "claude-code"]).await.unwrap(), "anthropic");
        assert_eq!(planner("", &["gemini"]).await.unwrap(), "gemini");
        assert_eq!(planner("openai", &["claude-code"]).await.unwrap(), "openai");
        assert!(planner("", &[]).await.unwrap_err().to_string().contains("Claude Code"));
        assert!(planner("nobody", &["anthropic"]).await.is_err());
    }
}
