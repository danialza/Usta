//! Every model Usta names, with its price. The one place to update when a
//! vendor releases or retires something: pickers, defaults, the planner's
//! prompt and the cost dashboard all read from here.
//!
//! Checked 2026-12-17 against platform.claude.com (pricing, deprecations),
//! developers.openai.com and ai.google.dev (models, pricing, deprecations).

/// USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub cached: f64,
    pub output: f64,
}

struct Model {
    id: &'static str,
    provider: &'static str,
    price: Price,
    /// Offered in pickers. The rest is only here to price old sessions.
    offered: bool,
}

const fn m(provider: &'static str, id: &'static str, input: f64, cached: f64, output: f64, offered: bool) -> Model {
    Model { id, provider, price: Price { input, cached, output }, offered }
}

/// The first offered model of a provider is its default.
const MODELS: &[Model] = &[
    m("anthropic", "claude-sonnet-5-5", 2.0, 0.10, 10.0, true),
    m("anthropic", "claude-opus-5-5", 4.0, 0.20, 20.0, true),
    m("anthropic", "claude-haiku-5-5", 0.10, 0.01, 0.50, true),
    m("anthropic", "claude-fable-5-2", 8.0, 0.20, 40.0, true),
    m("anthropic", "claude-fable-5-1", 10.0, 0.25, 50.0, false),
    m("anthropic", "claude-fable-5", 10.0, 1.0, 50.0, false),
    m("anthropic", "claude-opus-5", 5.0, 0.50, 25.0, false),
    m("anthropic", "claude-opus-4-8", 5.0, 0.50, 25.0, false),
    m("anthropic", "claude-opus-4-7", 5.0, 0.50, 25.0, false),
    m("anthropic", "claude-opus-4-6", 5.0, 0.50, 25.0, false),
    m("anthropic", "claude-opus-4-5", 5.0, 0.50, 25.0, false),
    m("anthropic", "claude-opus-4", 15.0, 1.50, 75.0, false),
    m("anthropic", "claude-sonnet-5", 2.0, 0.20, 10.0, false),
    m("anthropic", "claude-sonnet-4", 3.0, 0.30, 15.0, false),
    m("anthropic", "claude-haiku-4-5", 1.0, 0.10, 5.0, false),
    // gpt-6.1-terra is left out: tools need another API than the one used
    // here, and Codex only knows it from 0.159.0 on.
    m("openai", "gpt-6.2-sol", 2.0, 0.10, 10.0, true),
    m("openai", "gpt-6.3-astra", 8.0, 0.40, 40.0, true),
    m("openai", "gpt-6-luna", 0.10, 0.01, 0.50, true),
    m("openai", "gpt-6.2-astra", 8.0, 0.40, 40.0, false),
    m("openai", "gpt-6.1-terra", 1.0, 0.05, 5.0, false),
    m("openai", "gpt-6.1-sol", 2.0, 0.10, 10.0, false),
    m("openai", "gpt-6-astra", 10.0, 1.0, 50.0, false),
    m("openai", "gpt-6-sol", 2.0, 0.20, 10.0, false),
    m("openai", "gpt-5.6-sol", 5.0, 0.50, 30.0, false),
    m("openai", "gpt-5.6-terra", 2.0, 0.20, 12.0, false),
    m("openai", "gpt-5.6-luna", 0.20, 0.02, 1.20, false),
    m("openai", "gpt-5.5", 5.0, 0.50, 30.0, false),
    m("openai", "gpt-5.4-mini", 0.75, 0.075, 4.50, false),
    m("openai", "gpt-5.4-nano", 0.20, 0.02, 1.25, false),
    m("openai", "gpt-5.4", 2.50, 0.25, 15.0, false),
    m("openai", "gpt-5.3-codex", 1.75, 0.175, 14.0, false),
    m("openai", "gpt-5.2", 1.75, 0.175, 14.0, false),
    m("openai", "gpt-5", 1.25, 0.125, 10.0, false),
    // The 3.8 Flash price doubles on 2027-01-01.
    m("gemini", "gemini-3.8-flash", 0.75, 0.075, 3.75, true),
    m("gemini", "gemini-4-carbon", 4.0, 0.20, 20.0, true),
    m("gemini", "gemini-4-neon", 3.0, 0.15, 15.0, true),
    m("gemini", "gemini-4-hydrogen", 1.50, 0.075, 7.50, true),
    m("gemini", "gemini-3.5-flash-lite", 0.30, 0.03, 2.50, true),
];

/// Claude Haiku 5.5 costs five times as much for prompts over 100K tokens.
pub const LONG_PROMPT: i64 = 100_000;

/// What the provider's pickers offer, default first.
pub fn offered(provider: &str) -> Vec<String> {
    MODELS.iter().filter(|m| m.offered && m.provider == provider).map(|m| m.id.into()).collect()
}

/// The model to use when nobody chose one.
pub fn default_for(provider: &str) -> String {
    offered(provider).into_iter().next().unwrap_or_default()
}

/// The quick, cheap one of these, for small jobs such as one short prompt.
pub fn quick(models: &[String]) -> String {
    models.iter().find(|m| ["haiku", "luna", "flash"].iter().any(|q| m.contains(q)))
        .or(models.first()).cloned().unwrap_or_default()
}

/// Models that no longer answer (gpt-4 ends 2027-01-14) and what took their
/// place: projects made earlier still name them in their role files.
const REPLACED: &[(&str, &str)] = &[
    ("claude-3-haiku", "claude-haiku-5-5"), ("claude-3-5-haiku", "claude-haiku-5-5"),
    ("claude-3-opus", "claude-opus-5-5"), ("claude-opus-4-1", "claude-opus-5-5"),
    ("claude-opus-4-2025", "claude-opus-5-5"), ("claude-opus-4-0", "claude-opus-5-5"),
    ("claude-3", "claude-sonnet-5-5"), ("claude-sonnet-4-5", "claude-sonnet-5-5"),
    ("claude-sonnet-4-2025", "claude-sonnet-5-5"), ("claude-sonnet-4-0", "claude-sonnet-5-5"),
    ("gpt-4o-mini", "gpt-6-luna"), ("gpt-4.1-mini", "gpt-6-luna"), ("gpt-4.1-nano", "gpt-6-luna"),
    ("gpt-5-mini", "gpt-6-luna"), ("gpt-5-nano", "gpt-6-luna"), ("gpt-3.5", "gpt-6-luna"),
    ("gpt-4", "gpt-6.2-sol"), ("gpt-5-", "gpt-6.2-sol"), ("o1", "gpt-6.2-sol"),
    ("o3", "gpt-6.2-sol"), ("o4-mini", "gpt-6.2-sol"),
    ("gemini-2.5-pro", "gemini-3.8-flash"), ("gemini-1.5-pro", "gemini-3.8-flash"),
    ("gemini-1", "gemini-3.5-flash-lite"), ("gemini-2", "gemini-3.5-flash-lite"),
];

/// The model to ask for when a role names `id`.
pub fn current(id: &str) -> String {
    if id == "gpt-5" { return "gpt-6.2-sol".into(); }
    REPLACED.iter().find(|(old, _)| id.starts_with(old)).map_or(id, |(_, new)| new).to_string()
}

/// Price of a model by its id, dated ids and CLI suffixes included
/// (`claude-haiku-4-5-20251001`, `claude-opus-5-5[1m]`). A model newer than
/// this table gets the default price of its vendor.
pub fn price(id: &str, prompt_tokens: i64) -> Price {
    let id = id.to_lowercase();
    let known = MODELS.iter()
        .filter(|m| id.strip_prefix(m.id).is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '.')))
        // "claude-sonnet-5" also begins "claude-sonnet-5-5".
        .max_by_key(|m| m.id.len());
    let family = || {
        let name = ["opus", "haiku", "fable", "sonnet", "astra", "luna", "sol"].into_iter().find(|f| id.contains(f));
        name.and_then(|f| MODELS.iter().find(|m| m.offered && m.id.contains(f)))
    };
    let vendor = if id.starts_with("gpt") || id.contains("codex") { "openai" }
        else if id.starts_with("gemini") { "gemini" } else { "anthropic" };
    let Some(found) = known.or_else(family).or_else(|| MODELS.iter().find(|m| m.provider == vendor)) else {
        return Price { input: 0.0, cached: 0.0, output: 0.0 };
    };
    let mut p = found.price;
    if found.id == "claude-haiku-5-5" && prompt_tokens > LONG_PROMPT {
        p = Price { input: p.input * 5.0, cached: p.cached * 5.0, output: p.output * 5.0 };
    }
    p
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_price_of_an_id() {
        let input = |id: &str| price(id, 0).input;
        assert_eq!(input("claude-sonnet-5-5"), 2.0);
        assert_eq!(price("claude-sonnet-5", 0).cached, 0.20);
        assert_eq!(price("claude-sonnet-5-5[1m]", 0).cached, 0.10);
        assert_eq!(input("claude-haiku-4-5-20251001"), 1.0);
        assert_eq!(input("claude-sonnet-4-6"), 3.0);
        assert_eq!(input("claude-opus-4-1-20250805"), 15.0);
        assert_eq!(input("claude-opus-4-7"), 5.0);
        assert_eq!(input("gpt-5-codex"), 1.25);
        assert_eq!(input("gpt-5.4-mini"), 0.75);
        // Not in the table yet: its family, then its vendor.
        assert_eq!(input("claude-opus-9"), 4.0);
        assert_eq!(input("gpt-9"), 2.0);
        assert_eq!(input("gemini-9-x"), 0.75);
    }

    #[test]
    fn long_prompts_cost_more_on_haiku() {
        assert_eq!(price("claude-haiku-5-5", LONG_PROMPT).input, 0.10);
        assert_eq!(price("claude-haiku-5-5", LONG_PROMPT + 1).output, 2.50);
        assert_eq!(price("claude-opus-5-5", LONG_PROMPT + 1).input, 4.0);
    }

    #[test]
    fn gone_models_are_replaced_by_ones_we_offer() {
        for (old, new) in REPLACED {
            assert_eq!(&current(old), new, "{old} is caught by an earlier row");
            assert!(MODELS.iter().any(|m| m.offered && m.id == *new), "{new} isn't offered");
        }
        assert_eq!(current("gpt-4o"), "gpt-6.2-sol");
        assert_eq!(current("claude-sonnet-4-5-20250929"), "claude-sonnet-5-5");
        for still in ["claude-sonnet-4-6", "claude-opus-4-7", "gpt-5.4", "gpt-6-luna", "gemini-3.8-flash", "qwen3-coder", "llama3.2"] {
            assert_eq!(current(still), still);
        }
    }

    #[test]
    fn small_jobs_go_to_the_small_model() {
        assert_eq!(quick(&offered("anthropic")), "claude-haiku-5-5");
        assert_eq!(quick(&offered("openai")), "gpt-6-luna");
        assert_eq!(quick(&["qwen3-coder".into()]), "qwen3-coder");
    }

    #[test]
    fn each_cloud_provider_has_a_default() {
        for p in ["anthropic", "openai", "gemini"] { assert!(!default_for(p).is_empty()); }
        assert_eq!(default_for("ollama"), "");
    }
}
