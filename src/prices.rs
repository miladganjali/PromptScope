//! API list prices, in US dollars per million tokens, to show what a session would cost on
//! the provider's API. Built in from the providers' price pages, and overridable in the
//! settings (`prices`). A subscription (Claude Pro, ChatGPT Plus…) is billed differently.

use serde::{Deserialize, Serialize};

/// When the built-in table was taken from the price pages.
pub const AS_OF: &str = "2026-12-10";

/// Dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Rate {
    pub input: f64,
    /// Writing the prompt cache (Anthropic's 5-minute write). Same as input elsewhere.
    pub cache_write: f64,
    pub cache_read: f64,
    pub output: f64,
}

/// A model's price: `rate`, or `long` for prompts longer than its threshold.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub rate: Rate,
    pub long: Option<(u64, Rate)>,
}

impl Price {
    /// The rate for a call whose prompt (input + cache) has `prompt_tokens` tokens.
    pub fn rate_for(&self, prompt_tokens: u64) -> Rate {
        match self.long {
            Some((over, r)) if prompt_tokens > over => r,
            _ => self.rate,
        }
    }
}

/// A price the user set in the settings; it wins over the built-in one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceOverride {
    /// A model id or its start, e.g. `claude-opus-5-5` or `gpt-6`.
    pub model: String,
    #[serde(flatten)]
    pub rate: Rate,
}

const fn r(input: f64, cache_write: f64, cache_read: f64, output: f64) -> Rate {
    Rate {
        input,
        cache_write,
        cache_read,
        output,
    }
}
const fn p(rate: Rate) -> Price {
    Price { rate, long: None }
}

/// Model id prefix → price. The longest matching prefix wins, so dated ids
/// (`claude-haiku-4-5-20251001`) match their model.
pub const BUILT_IN: &[(&str, Price)] = &[
    // Anthropic (platform.claude.com pricing). Cache write = 5-minute write.
    ("claude-fable-5-2", p(r(8.0, 10.0, 0.20, 40.0))),
    ("claude-mythos-5-2", p(r(8.0, 10.0, 0.20, 40.0))),
    ("claude-fable-5-1", p(r(10.0, 12.50, 0.25, 50.0))),
    ("claude-mythos-5-1", p(r(10.0, 12.50, 0.25, 50.0))),
    ("claude-fable-5", p(r(10.0, 12.50, 1.0, 50.0))),
    ("claude-mythos-5", p(r(10.0, 12.50, 1.0, 50.0))),
    ("claude-opus-5-5", p(r(4.0, 5.0, 0.20, 20.0))),
    ("claude-opus-5", p(r(5.0, 6.25, 0.50, 25.0))),
    ("claude-opus-4-8", p(r(5.0, 6.25, 0.50, 25.0))),
    ("claude-opus-4-7", p(r(5.0, 6.25, 0.50, 25.0))),
    ("claude-opus-4-6", p(r(5.0, 6.25, 0.50, 25.0))),
    ("claude-opus-4-5", p(r(5.0, 6.25, 0.50, 25.0))),
    ("claude-opus-4-1", p(r(15.0, 18.75, 1.50, 75.0))),
    ("claude-opus-4", p(r(15.0, 18.75, 1.50, 75.0))),
    ("claude-sonnet-5-5", p(r(2.0, 2.50, 0.10, 10.0))),
    ("claude-sonnet-5", p(r(2.0, 2.50, 0.20, 10.0))),
    ("claude-sonnet-4-6", p(r(3.0, 3.75, 0.30, 15.0))),
    ("claude-sonnet-4-5", p(r(3.0, 3.75, 0.30, 15.0))),
    ("claude-sonnet-4", p(r(3.0, 3.75, 0.30, 15.0))),
    (
        "claude-haiku-5-5",
        Price {
            rate: r(0.10, 0.125, 0.01, 0.50),
            long: Some((100_000, r(0.50, 0.625, 0.05, 2.50))),
        },
    ),
    ("claude-haiku-4-5", p(r(1.0, 1.25, 0.10, 5.0))),
    // OpenAI (developers.openai.com pricing, Standard tier, prompts up to 272K). OpenAI's
    // usage reports no cache writes, so that price is the input price.
    ("gpt-6.2-astra", p(r(8.0, 8.0, 0.40, 40.0))),
    ("gpt-6.2-sol", p(r(2.0, 2.0, 0.10, 10.0))),
    ("gpt-6-astra", p(r(10.0, 10.0, 1.0, 50.0))),
    ("gpt-6.1-sol", p(r(2.0, 2.0, 0.10, 10.0))),
    ("gpt-6.1-terra", p(r(1.0, 1.0, 0.05, 5.0))),
    ("gpt-6-luna", p(r(0.10, 0.10, 0.01, 0.50))),
    ("gpt-6-sol", p(r(2.0, 2.0, 0.20, 10.0))),
    ("gpt-5.6-sol", p(r(5.0, 5.0, 0.50, 30.0))),
    ("gpt-5.6-terra", p(r(2.0, 2.0, 0.20, 12.0))),
    ("gpt-5.6-luna", p(r(0.20, 0.20, 0.02, 1.20))),
    ("gpt-5.5-pro", p(r(30.0, 30.0, 30.0, 180.0))),
    ("gpt-5.5", p(r(5.0, 5.0, 0.50, 30.0))),
    ("gpt-5.4-pro", p(r(30.0, 30.0, 30.0, 180.0))),
    ("gpt-5.4-mini", p(r(0.75, 0.75, 0.075, 4.50))),
    ("gpt-5.4-nano", p(r(0.20, 0.20, 0.02, 1.25))),
    ("gpt-5.4", p(r(2.50, 2.50, 0.25, 15.0))),
    ("gpt-5.3-codex", p(r(1.75, 1.75, 0.175, 14.0))),
    ("gpt-5.2-pro", p(r(21.0, 21.0, 21.0, 168.0))),
    ("gpt-5.2", p(r(1.75, 1.75, 0.175, 14.0))),
    ("gpt-5.1", p(r(1.25, 1.25, 0.125, 10.0))),
    ("gpt-5-pro", p(r(15.0, 15.0, 15.0, 120.0))),
    ("gpt-5-mini", p(r(0.25, 0.25, 0.025, 2.0))),
    ("gpt-5-nano", p(r(0.05, 0.05, 0.005, 0.40))),
    ("gpt-5", p(r(1.25, 1.25, 0.125, 10.0))),
    ("gpt-4.1-mini", p(r(0.40, 0.40, 0.10, 1.60))),
    ("gpt-4.1", p(r(2.0, 2.0, 0.50, 8.0))),
    ("gpt-4o-mini", p(r(0.15, 0.15, 0.075, 0.60))),
    ("gpt-4o", p(r(2.50, 2.50, 1.25, 10.0))),
    ("o3-pro", p(r(20.0, 20.0, 20.0, 80.0))),
    ("o3", p(r(2.0, 2.0, 0.50, 8.0))),
    ("chat-latest", p(r(5.0, 5.0, 0.50, 30.0))),
    // Google Gemini (aistudio.google.com pricing, paid tier, text). Some prices change on
    // 1 January 2027; these are the 2026 ones.
    ("gemini-4-carbon", p(r(4.0, 4.0, 0.20, 20.0))),
    ("gemini-4-neon", p(r(3.0, 3.0, 0.15, 15.0))),
    ("gemini-4-hydrogen", p(r(1.50, 1.50, 0.075, 7.50))),
    ("gemini-4-argon", p(r(4.0, 4.0, 0.20, 20.0))),
    ("gemini-3.8-flash", p(r(0.75, 0.75, 0.075, 3.75))),
    ("gemini-3.6-flash", p(r(0.75, 0.75, 0.075, 3.75))),
    ("gemini-3.5-flash-lite", p(r(0.30, 0.30, 0.03, 2.50))),
    ("gemini-3.1-flash-lite", p(r(0.25, 0.25, 0.025, 1.50))),
    (
        "gemini-3.1-pro",
        Price {
            rate: r(2.0, 2.0, 0.20, 12.0),
            long: Some((200_000, r(4.0, 4.0, 0.40, 18.0))),
        },
    ),
    ("gemini-3-flash", p(r(0.50, 0.50, 0.05, 3.0))),
    ("gemini-2.5-flash-lite", p(r(0.10, 0.10, 0.01, 0.40))),
];

/// Lowercase, without a provider or path prefix (`models/`, `anthropic/`).
fn normalise(model: &str) -> String {
    let m = model.trim().to_ascii_lowercase();
    m.rsplit('/').next().unwrap_or(&m).to_string()
}

/// The prices to use: the user's overrides, then the built-in table.
#[derive(Debug, Clone, Default)]
pub struct Prices {
    pub overrides: Vec<PriceOverride>,
}

impl Prices {
    pub fn new(overrides: &[PriceOverride]) -> Self {
        Self {
            overrides: overrides.to_vec(),
        }
    }

    /// The price of `model`, or None when neither table knows it.
    pub fn find(&self, model: &str) -> Option<Price> {
        let m = normalise(model);
        let best = |items: Vec<(String, Price)>| {
            items
                .into_iter()
                .filter(|(k, _)| !k.is_empty() && m.starts_with(k.as_str()))
                .max_by_key(|(k, _)| k.len())
                .map(|(_, p)| p)
        };
        best(
            self.overrides
                .iter()
                .map(|o| (normalise(&o.model), p(o.rate)))
                .collect(),
        )
        .or_else(|| best(BUILT_IN.iter().map(|(k, p)| (k.to_string(), *p)).collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_prefix_wins() {
        let ps = Prices::default();
        assert_eq!(ps.find("claude-opus-5-5").unwrap().rate.input, 4.0);
        assert_eq!(ps.find("claude-opus-5").unwrap().rate.input, 5.0);
        assert_eq!(
            ps.find("claude-haiku-4-5-20251001").unwrap().rate.output,
            5.0
        );
        assert_eq!(
            ps.find("models/gemini-3.1-pro-preview").unwrap().rate.input,
            2.0
        );
        assert_eq!(ps.find("gpt-5-mini-2025").unwrap().rate.input, 0.25);
        assert!(ps.find("some-new-model").is_none());
    }

    #[test]
    fn long_prompts_use_their_own_rate() {
        let h = Prices::default().find("claude-haiku-5-5").unwrap();
        assert_eq!(h.rate_for(50_000).input, 0.10);
        assert_eq!(h.rate_for(150_000).input, 0.50);
    }

    #[test]
    fn an_override_wins() {
        let ps = Prices::new(&[PriceOverride {
            model: "claude-opus-5".into(),
            rate: r(1.0, 1.0, 0.1, 2.0),
        }]);
        // The override is shorter than the built-in `claude-opus-5-5`, and still wins.
        assert_eq!(ps.find("claude-opus-5-5").unwrap().rate.input, 1.0);
        assert_eq!(ps.find("my-local-model"), None);
    }

    #[test]
    fn every_built_in_rate_is_sane() {
        for (k, p) in BUILT_IN {
            assert_eq!(k.to_ascii_lowercase(), *k);
            for rate in [Some(p.rate), p.long.map(|l| l.1)].into_iter().flatten() {
                assert!(rate.input > 0.0 && rate.output >= rate.input, "{k}");
                assert!(
                    rate.cache_read <= rate.input && rate.cache_write >= rate.input,
                    "{k}"
                );
            }
        }
    }
}
