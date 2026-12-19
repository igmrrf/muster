//! Informational USD estimates from a static, config-overridable price table (SPEC §10.2).
//!
//! No prices are fetched from the network. Local providers (`count_toward_budget = false`)
//! always estimate `$0 (local)`. Cloud models are priced from `[ai.prices."<model>"]` first, then
//! from [`BUILTIN_PRICES`].
//!
//! **The built-in prices are estimates as of the date on each row; override them in config with
//! `[ai.prices."<model>"]`.** Published prices change and are never fetched. A model in neither
//! table is unknown: it estimates `—` and its `ai_usage.cost_usd` is stored as NULL.

use muster_core::config::{AiConfig, AiPriceConfig};

/// An estimate.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Estimate {
    /// Local provider: `$0 (local)`.
    Local,
    /// Known price.
    Usd(f64),
    /// No price for this model: `—`.
    Unknown,
}

impl Estimate {
    /// Display label.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Local => "$0 (local)".to_owned(),
            Self::Usd(v) => format!("${v:.2}"),
            Self::Unknown => "—".to_owned(),
        }
    }

    /// USD value for `ai_usage.cost_usd`: `Some(0.0)` when local, `None` (SQL NULL) when the
    /// model has no price.
    #[must_use]
    pub const fn usd(&self) -> Option<f64> {
        match self {
            Self::Usd(v) => Some(*v),
            Self::Local => Some(0.0),
            Self::Unknown => None,
        }
    }

    /// Sum two estimates (unknown is sticky, local is neutral).
    #[must_use]
    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Unknown, _) | (_, Self::Unknown) => Self::Unknown,
            (Self::Usd(a), Self::Usd(b)) => Self::Usd(a + b),
            (Self::Usd(a), Self::Local) | (Self::Local, Self::Usd(a)) => Self::Usd(a),
            (Self::Local, Self::Local) => Self::Local,
        }
    }
}

/// Where the Anthropic rows come from: Anthropic's published first-party API rates, as cached
/// by the `claude-api` reference on this date.
const ANTHROPIC_AS_OF: &str = "2026-11-03";
/// Where the other rows come from: the providers' published list prices as known when the
/// defaults were chosen.
const OTHERS_AS_OF: &str = "2025-12";

/// Built-in price table (USD per million tokens) for the preset default models and the current
/// Claude family.
///
/// ESTIMATES AS OF THE `as_of` DATE ON EACH ROW; OVERRIDE IN CONFIG with `[ai.prices."<model>"]`.
/// Only prices that could be stated with confidence are listed. Default models left out on
/// purpose (estimate `—`): `gemini-2.5-pro` (tiered by prompt length, cache-read rate not
/// certain) and `openrouter/auto` (price depends on the model OpenRouter picks).
/// Tiered rows use the lower tier: `claude-haiku-5-5` (prompts up to 100K tokens) and `grok-4`
/// (prompts up to 128K tokens).
pub const BUILTIN_PRICES: &[(&str, AiPriceStatic)] = &[
    (
        "claude-opus-5-5",
        AiPriceStatic::new(4.0, 20.0, 0.20, ANTHROPIC_AS_OF),
    ),
    (
        "claude-sonnet-5-5",
        AiPriceStatic::new(2.0, 10.0, 0.10, ANTHROPIC_AS_OF),
    ),
    (
        "claude-haiku-5-5",
        // Input and output are Anthropic API rates; the cache-read rate (0.01) is an
        // estimate, not from a published source (P-94). Override with `[ai.prices]`.
        AiPriceStatic::new(0.10, 0.50, 0.01, ANTHROPIC_AS_OF),
    ),
    (
        "claude-fable-5-2",
        AiPriceStatic::new(8.0, 40.0, 0.20, ANTHROPIC_AS_OF),
    ),
    (
        "gpt-5.1",
        AiPriceStatic::new(1.25, 10.0, 0.125, OTHERS_AS_OF),
    ),
    ("grok-4", AiPriceStatic::new(3.0, 15.0, 0.75, OTHERS_AS_OF)),
    (
        "deepseek-chat",
        AiPriceStatic::new(0.28, 0.42, 0.028, OTHERS_AS_OF),
    ),
];

/// A static price row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AiPriceStatic {
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
    pub cache_read_per_mtok: f64,
    /// Date the estimate was taken (`YYYY-MM-DD` or `YYYY-MM`); empty for config overrides.
    pub as_of: &'static str,
}

impl AiPriceStatic {
    /// A built-in row.
    #[must_use]
    pub const fn new(input: f64, output: f64, cache_read: f64, as_of: &'static str) -> Self {
        Self {
            input_per_mtok: input,
            output_per_mtok: output,
            cache_read_per_mtok: cache_read,
            as_of,
        }
    }
}

/// The price used for `model`: `[ai.prices."<model>"]` wins over [`BUILTIN_PRICES`].
#[must_use]
pub fn price_for(cfg: &AiConfig, model: &str) -> Option<AiPriceStatic> {
    if let Some(AiPriceConfig {
        input_per_mtok,
        output_per_mtok,
        cache_read_per_mtok,
    }) = cfg.prices.get(model)
    {
        return Some(AiPriceStatic {
            input_per_mtok: *input_per_mtok,
            output_per_mtok: *output_per_mtok,
            cache_read_per_mtok: cache_read_per_mtok.unwrap_or(*input_per_mtok),
            as_of: "",
        });
    }
    BUILTIN_PRICES
        .iter()
        .find(|(m, _)| *m == model)
        .map(|(_, p)| *p)
}

/// Estimate the cost of `(input, output, cache_read)` tokens on `model`.
#[must_use]
pub fn estimate(
    cfg: &AiConfig,
    local: bool,
    model: &str,
    input: u64,
    output: u64,
    cache_read: u64,
) -> Estimate {
    if local {
        return Estimate::Local;
    }
    let Some(p) = price_for(cfg, model) else {
        return Estimate::Unknown;
    };
    #[allow(clippy::cast_precision_loss)]
    let usd = (input as f64 * p.input_per_mtok
        + output as f64 * p.output_per_mtok
        + cache_read as f64 * p.cache_read_per_mtok)
        / 1_000_000.0;
    Estimate::Usd(usd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_unknown_and_configured_prices() {
        let mut cfg = AiConfig::default();
        assert_eq!(
            estimate(&cfg, true, "qwen", 10, 10, 0).label(),
            "$0 (local)"
        );
        assert_eq!(
            estimate(&cfg, false, "custom-model", 10, 10, 0).label(),
            "—"
        );
        cfg.prices.insert(
            "custom-model".into(),
            AiPriceConfig {
                input_per_mtok: 2.0,
                output_per_mtok: 10.0,
                cache_read_per_mtok: Some(0.2),
            },
        );
        let e = estimate(&cfg, false, "custom-model", 1_000_000, 100_000, 1_000_000);
        assert_eq!(e.label(), "$3.20");
        assert_eq!(Estimate::Local.combine(e).label(), "$3.20");
        assert_eq!(e.combine(Estimate::Unknown).label(), "—");
    }

    #[test]
    fn storage_value_is_null_only_for_unknown_models() {
        let cfg = AiConfig::default();
        assert_eq!(estimate(&cfg, false, "custom-model", 10, 10, 0).usd(), None);
        assert_eq!(
            estimate(&cfg, true, "custom-model", 10, 10, 0).usd(),
            Some(0.0)
        );
        assert_eq!(Estimate::Usd(1.5).usd(), Some(1.5));
    }

    #[test]
    fn builtin_table_prices_the_default_models() {
        let cfg = AiConfig::default();
        // 1M input + 1M output + 1M cache read on each priced default.
        let cases = [
            ("claude-opus-5-5", 24.20),
            ("claude-sonnet-5-5", 12.10),
            ("claude-haiku-5-5", 0.61),
            ("claude-fable-5-2", 48.20),
            ("gpt-5.1", 11.375),
            ("grok-4", 18.75),
            ("deepseek-chat", 0.728),
        ];
        for (model, want) in cases {
            let Estimate::Usd(v) = estimate(&cfg, false, model, 1_000_000, 1_000_000, 1_000_000)
            else {
                panic!("{model} should be priced");
            };
            assert!((v - want).abs() < 1e-9, "{model}: {v} != {want}");
            assert!(!price_for(&cfg, model).unwrap().as_of.is_empty());
        }
        // Small calls: 12_000 in + 800 out + 50_000 cache read on Opus 5.5.
        let e = estimate(&cfg, false, "claude-opus-5-5", 12_000, 800, 50_000);
        assert_eq!(e.usd().map(|v| (v * 1e6).round()), Some(74_000.0));
        assert_eq!(e.label(), "$0.07");
        // Deliberately unpriced defaults stay unknown.
        for model in ["gemini-2.5-pro", "openrouter/auto"] {
            assert_eq!(estimate(&cfg, false, model, 1, 1, 1), Estimate::Unknown);
        }
    }

    #[test]
    fn config_price_overrides_the_builtin_row() {
        let mut cfg = AiConfig::default();
        cfg.prices.insert(
            "claude-opus-5-5".into(),
            AiPriceConfig {
                input_per_mtok: 1.0,
                output_per_mtok: 2.0,
                cache_read_per_mtok: None,
            },
        );
        let p = price_for(&cfg, "claude-opus-5-5").unwrap();
        assert_eq!(p.as_of, "");
        // Cache read defaults to the input price in an override.
        let e = estimate(
            &cfg,
            false,
            "claude-opus-5-5",
            1_000_000,
            1_000_000,
            1_000_000,
        );
        assert_eq!(e, Estimate::Usd(4.0));
        // Other built-in rows are untouched.
        assert_eq!(
            estimate(&cfg, false, "claude-sonnet-5-5", 1_000_000, 0, 0),
            Estimate::Usd(2.0)
        );
    }
}
