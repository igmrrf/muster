//! Provider / model / effort routing per feature (SPEC §10.1, §10.2).
//!
//! Resolution order:
//!
//! - **Provider:** one-shot `--provider` > `[ai.features.<name>] provider` > `ai.provider`.
//!   `"auto"` walks [`AUTO_ORDER`] (`anthropic` → `openai` → `gemini` → `xai` → `deepseek` →
//!   `openrouter`) and takes the first provider with a credential **and** a usable model, so a
//!   provider whose `default_model` was cleared is skipped for a later one. Only when no
//!   credentialed provider has a model does it pick the first credentialed one (which then
//!   reports the actionable "no model configured" error). `ollama` and custom endpoints are
//!   never auto-selected or probed.
//! - **Model:** one-shot `--model` > `[ai.features.<name>] model` > `ai.model` (only when the
//!   provider was not overridden per feature / per call) > the provider's `default_model`.
//! - **Effort:** `[ai.features.<name>] effort` > the feature default.

use std::time::Duration;

use muster_core::SecretString;
use muster_core::config::AiConfig;
use muster_sync::SecretStore;

use crate::AiError;
use crate::credentials::{self, CredentialSource, EnvSource};
use crate::preset::{AUTO_ORDER, ProviderSpec, resolve_spec};

/// The AI features (plus the Settings connection test).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Feature {
    Parse,
    Brief,
    Summary,
    Weekly,
    Plan,
    Breakdown,
    Digest,
    Ask,
    /// Settings → AI `t` / `muster auth ai` round trip (routes like the global settings).
    Test,
}

impl Feature {
    /// The eight user-facing features of SPEC §10.1.
    pub const ALL: [Self; 8] = [
        Self::Parse,
        Self::Brief,
        Self::Summary,
        Self::Weekly,
        Self::Plan,
        Self::Breakdown,
        Self::Digest,
        Self::Ask,
    ];

    /// `[ai.features.<key>]` key, also stored in `ai_usage.feature`.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Parse => "parse",
            Self::Brief => "brief",
            Self::Summary => "summary",
            Self::Weekly => "weekly",
            Self::Plan => "plan",
            Self::Breakdown => "breakdown",
            Self::Digest => "digest",
            Self::Ask => "ask",
            Self::Test => "test",
        }
    }

    /// Parse a feature key.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .chain([Self::Test])
            .find(|f| f.key() == raw)
    }

    /// Default effort (SPEC §10.1 table).
    #[must_use]
    pub const fn default_effort(self) -> Effort {
        match self {
            Self::Parse | Self::Digest | Self::Test => Effort::Low,
            Self::Plan => Effort::High,
            _ => Effort::Medium,
        }
    }

    /// Streams SSE (`brief`, `summary`, `weekly`, `digest`, `ask`, `test`).
    #[must_use]
    pub const fn streams(self) -> bool {
        !self.structured()
    }

    /// Uses structured JSON output (`parse`, `plan`, `breakdown`).
    #[must_use]
    pub const fn structured(self) -> bool {
        matches!(self, Self::Parse | Self::Plan | Self::Breakdown)
    }
}

/// Logical reasoning effort.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
    Low,
    Medium,
    High,
}

impl Effort {
    /// Wire / config spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Parse `low` / `medium` / `high`.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "low" => Some(Self::Low),
            "medium" => Some(Self::Medium),
            "high" => Some(Self::High),
            _ => None,
        }
    }
}

/// Connect / idle timeouts and the retry delay base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// TCP / TLS connect timeout (10 s).
    pub connect: Duration,
    /// Max wait for response headers and between stream chunks (60 s, 90 s for `high` plan).
    pub idle: Duration,
    /// Base delay of the single retry (jittered up to 2x); `retry-after` wins when present.
    pub retry_base: Duration,
    /// Longest `retry-after` honoured; longer waits fail without retrying.
    pub retry_cap: Duration,
}

impl Timeouts {
    /// Production timeouts for `feature` at `effort`.
    #[must_use]
    pub fn for_feature(feature: Feature, effort: Effort) -> Self {
        let idle = if feature == Feature::Plan && effort == Effort::High {
            90
        } else {
            60
        };
        Self {
            connect: Duration::from_secs(10),
            idle: Duration::from_secs(idle),
            retry_base: Duration::from_secs(1),
            retry_cap: Duration::from_secs(30),
        }
    }
}

/// One-shot CLI overrides (`--provider`, `--model`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overrides {
    pub provider: Option<String>,
    pub model: Option<String>,
}

/// A fully resolved call target.
#[derive(Debug, Clone)]
pub struct Route {
    pub feature: Feature,
    pub spec: ProviderSpec,
    pub model: String,
    pub effort: Effort,
    pub credential: CredentialSource,
    /// API key (never logged; `Debug` prints `[REDACTED]`).
    pub key: Option<SecretString>,
    pub timeouts: Timeouts,
}

/// Why no route could be resolved (each carries an actionable hint).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    #[error("AI is turned off (ai.enabled = false)")]
    Disabled,
    #[error("the `{0}` AI feature is turned off ([ai.features.{0}] enabled = false)")]
    FeatureDisabled(&'static str),
    #[error(
        "no AI provider configured: set an API key with `muster auth ai <provider>` or an env var (ANTHROPIC_API_KEY, OPENAI_API_KEY, ...)"
    )]
    NoProvider,
    #[error("unknown AI provider `{0}`")]
    UnknownProvider(String),
    #[error("{0}")]
    Config(String),
    #[error("no API key for `{provider}`: run `muster auth ai {provider}`{env_hint}")]
    MissingCredential { provider: String, env_hint: String },
    #[error(
        "no model configured for `{provider}`: set [ai.providers.{provider}] default_model (or ai.model / [ai.features.<name>] model)"
    )]
    NoModel { provider: String },
}

/// Provider id chosen for `feature` (without checking credentials for explicit ids).
///
/// `has_credential` is consulted only for `"auto"`, in [`AUTO_ORDER`]; `ollama` is never
/// probed.
pub fn resolve_provider_id(
    cfg: &AiConfig,
    feature: Feature,
    overrides: &Overrides,
    has_credential: &dyn Fn(&ProviderSpec) -> bool,
) -> Result<String, RouteError> {
    let chosen = overrides
        .provider
        .clone()
        .or_else(|| {
            cfg.features
                .get(feature.key())
                .and_then(|f| f.provider.clone())
        })
        .unwrap_or_else(|| cfg.provider.clone());
    let chosen = chosen.trim();
    if chosen.is_empty() || chosen == "auto" {
        for id in AUTO_ORDER {
            if let Ok(spec) = resolve_spec(cfg, id)
                && has_credential(&spec)
            {
                return Ok(id.to_owned());
            }
        }
        return Err(RouteError::NoProvider);
    }
    Ok(chosen.to_owned())
}

/// Resolve the full route for `feature`.
pub fn route(
    cfg: &AiConfig,
    feature: Feature,
    overrides: &Overrides,
    env: &dyn EnvSource,
    store: &dyn SecretStore,
) -> Result<Route, RouteError> {
    if !cfg.enabled {
        return Err(RouteError::Disabled);
    }
    let feature_cfg = cfg.features.get(feature.key());
    if feature != Feature::Test && feature_cfg.and_then(|f| f.enabled) == Some(false) {
        return Err(RouteError::FeatureDisabled(feature.key()));
    }
    let provider_overridden =
        overrides.provider.is_some() || feature_cfg.and_then(|f| f.provider.as_ref()).is_some();
    let model_for = |spec: &ProviderSpec| -> Option<String> {
        overrides
            .model
            .clone()
            .or_else(|| feature_cfg.and_then(|f| f.model.clone()))
            .or_else(|| {
                if provider_overridden {
                    None
                } else {
                    cfg.model.clone()
                }
            })
            .or_else(|| spec.default_model.clone())
            .map(|m| m.trim().to_owned())
            .filter(|m| !m.is_empty())
    };
    let has_key = |spec: &ProviderSpec| credentials::resolve(spec, env, store).source.is_usable();
    // `auto`: prefer the first provider that has both a key and a model; fall back to the first
    // with a key so the error names it.
    let id = match resolve_provider_id(cfg, feature, overrides, &|spec| {
        model_for(spec).is_some() && has_key(spec)
    }) {
        Err(RouteError::NoProvider) => resolve_provider_id(cfg, feature, overrides, &has_key)?,
        other => other?,
    };
    let spec = resolve_spec(cfg, &id).map_err(|e| match e {
        AiError::UnknownProvider(id) => RouteError::UnknownProvider(id),
        other => RouteError::Config(other.to_string()),
    })?;
    let cred = credentials::resolve(&spec, env, store);
    if !cred.source.is_usable() {
        let env_hint = spec
            .env_var
            .as_ref()
            .map(|v| format!(" or set {v}"))
            .unwrap_or_default();
        return Err(RouteError::MissingCredential {
            provider: spec.id,
            env_hint,
        });
    }
    let model = model_for(&spec).ok_or_else(|| RouteError::NoModel {
        provider: spec.id.clone(),
    })?;
    let effort = feature_cfg
        .and_then(|f| f.effort.as_deref())
        .and_then(Effort::parse)
        .unwrap_or_else(|| feature.default_effort());
    Ok(Route {
        feature,
        timeouts: Timeouts::for_feature(feature, effort),
        spec,
        model,
        effort,
        credential: cred.source,
        key: cred.key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credentials::MapEnv;
    use muster_core::config::{AiFeatureConfig, AiProviderConfig};
    use muster_sync::secrets::MemoryStore;
    use std::cell::RefCell;

    fn models(cfg: &mut AiConfig) {
        for id in [
            "openai",
            "gemini",
            "xai",
            "deepseek",
            "openrouter",
            "ollama",
        ] {
            cfg.providers.insert(
                id.into(),
                AiProviderConfig {
                    default_model: Some(format!("{id}-model")),
                    ..Default::default()
                },
            );
        }
    }

    #[test]
    fn auto_walks_the_cloud_order_and_never_probes_ollama() {
        let mut cfg = AiConfig::default();
        models(&mut cfg);
        let probed = RefCell::new(Vec::new());
        let none = |spec: &ProviderSpec| {
            probed.borrow_mut().push(spec.id.clone());
            false
        };
        assert_eq!(
            resolve_provider_id(&cfg, Feature::Brief, &Overrides::default(), &none),
            Err(RouteError::NoProvider)
        );
        assert_eq!(
            *probed.borrow(),
            vec![
                "anthropic",
                "openai",
                "gemini",
                "xai",
                "deepseek",
                "openrouter"
            ]
        );

        // Each provider wins when it is the first with a key, in the SPEC order.
        let env_vars = [
            ("anthropic", "ANTHROPIC_API_KEY"),
            ("openai", "OPENAI_API_KEY"),
            ("gemini", "GEMINI_API_KEY"),
            ("xai", "XAI_API_KEY"),
            ("deepseek", "DEEPSEEK_API_KEY"),
            ("openrouter", "OPENROUTER_API_KEY"),
        ];
        for (i, (id, _)) in env_vars.iter().enumerate() {
            let pairs: Vec<(&str, &str)> = env_vars[i..].iter().map(|(_, v)| (*v, "k")).collect();
            let env = MapEnv::with(&pairs);
            let r = route(
                &cfg,
                Feature::Brief,
                &Overrides::default(),
                &env,
                &MemoryStore::new(),
            )
            .unwrap();
            assert_eq!(r.spec.id, *id);
        }
        // Keychain keys count too.
        let store = MemoryStore::with(&[("ai_gemini_api_key", "k")]);
        let r = route(
            &cfg,
            Feature::Brief,
            &Overrides::default(),
            &MapEnv::new(),
            &store,
        )
        .unwrap();
        assert_eq!(r.spec.id, "gemini");
        assert_eq!(r.credential, CredentialSource::Store("memory"));
        // Ollama with a model configured is still never auto-selected.
        assert_eq!(
            route(
                &cfg,
                Feature::Brief,
                &Overrides::default(),
                &MapEnv::new(),
                &MemoryStore::new()
            )
            .unwrap_err(),
            RouteError::NoProvider
        );
    }

    #[test]
    fn per_feature_routing_and_overrides() {
        let mut cfg = AiConfig::default();
        models(&mut cfg);
        cfg.model = Some("global-model".into());
        cfg.features.insert(
            "parse".into(),
            AiFeatureConfig {
                provider: Some("ollama".into()),
                ..Default::default()
            },
        );
        cfg.features.insert(
            "plan".into(),
            AiFeatureConfig {
                effort: Some("medium".into()),
                model: Some("plan-model".into()),
                ..Default::default()
            },
        );
        cfg.features.insert(
            "digest".into(),
            AiFeatureConfig {
                enabled: Some(false),
                ..Default::default()
            },
        );
        let env = MapEnv::with(&[("ANTHROPIC_API_KEY", "k")]);
        let store = MemoryStore::new();
        let brief = route(&cfg, Feature::Brief, &Overrides::default(), &env, &store).unwrap();
        assert_eq!(
            (brief.spec.id.as_str(), brief.model.as_str()),
            ("anthropic", "global-model")
        );
        assert_eq!(brief.effort, Effort::Medium);
        assert_eq!(brief.timeouts.idle, Duration::from_secs(60));
        // Feature provider override: global model does not leak to another provider.
        let parse = route(&cfg, Feature::Parse, &Overrides::default(), &env, &store).unwrap();
        assert_eq!(
            (parse.spec.id.as_str(), parse.model.as_str()),
            ("ollama", "ollama-model")
        );
        assert_eq!(parse.credential, CredentialSource::NotRequired);
        assert_eq!(parse.effort, Effort::Low);
        let plan = route(&cfg, Feature::Plan, &Overrides::default(), &env, &store).unwrap();
        assert_eq!(plan.model, "plan-model");
        assert_eq!(plan.effort, Effort::Medium);
        assert_eq!(plan.timeouts.idle, Duration::from_secs(60));
        cfg.features.remove("plan");
        let plan = route(&cfg, Feature::Plan, &Overrides::default(), &env, &store).unwrap();
        assert_eq!(plan.effort, Effort::High);
        assert_eq!(plan.timeouts.idle, Duration::from_secs(90));
        assert_eq!(
            route(&cfg, Feature::Digest, &Overrides::default(), &env, &store).unwrap_err(),
            RouteError::FeatureDisabled("digest")
        );
        // One-shot overrides win.
        let one = route(
            &cfg,
            Feature::Brief,
            &Overrides {
                provider: Some("openai".into()),
                model: Some("cli-model".into()),
            },
            &MapEnv::with(&[("OPENAI_API_KEY", "k")]),
            &store,
        )
        .unwrap();
        assert_eq!(
            (one.spec.id.as_str(), one.model.as_str()),
            ("openai", "cli-model")
        );
        // Explicit provider without a key: actionable error naming the env var.
        let err = route(
            &cfg,
            Feature::Brief,
            &Overrides {
                provider: Some("xai".into()),
                model: None,
            },
            &MapEnv::new(),
            &store,
        )
        .unwrap_err();
        assert!(err.to_string().contains("muster auth ai xai"));
        assert!(err.to_string().contains("XAI_API_KEY"));
        cfg.enabled = false;
        assert_eq!(
            route(&cfg, Feature::Brief, &Overrides::default(), &env, &store).unwrap_err(),
            RouteError::Disabled
        );
    }

    fn clear_default(cfg: &mut AiConfig, id: &str) {
        cfg.providers.insert(
            id.into(),
            AiProviderConfig {
                default_model: Some(String::new()),
                ..Default::default()
            },
        );
    }

    #[test]
    fn auto_uses_shipped_defaults_with_only_an_openai_key() {
        let cfg = AiConfig::default();
        let env = MapEnv::with(&[("OPENAI_API_KEY", "k")]);
        for f in Feature::ALL {
            let r = route(&cfg, f, &Overrides::default(), &env, &MemoryStore::new()).unwrap();
            assert_eq!(
                (r.spec.id.as_str(), r.model.as_str()),
                ("openai", "gpt-5.1")
            );
        }
        // Every auto-order provider routes to its own shipped default on its own key.
        for (id, model) in crate::preset::DEFAULT_MODELS {
            let store = MemoryStore::with(&[(format!("ai_{id}_api_key").as_str(), "k")]);
            let r = route(
                &cfg,
                Feature::Brief,
                &Overrides::default(),
                &MapEnv::new(),
                &store,
            )
            .unwrap();
            assert_eq!((r.spec.id.as_str(), r.model.as_str()), (id, model));
        }
    }

    #[test]
    fn auto_falls_through_past_a_provider_without_a_model() {
        let mut cfg = AiConfig::default();
        clear_default(&mut cfg, "anthropic");
        clear_default(&mut cfg, "openai");
        let env = MapEnv::with(&[
            ("ANTHROPIC_API_KEY", "k"),
            ("OPENAI_API_KEY", "k"),
            ("DEEPSEEK_API_KEY", "k"),
        ]);
        let store = MemoryStore::new();
        let r = route(&cfg, Feature::Brief, &Overrides::default(), &env, &store).unwrap();
        assert_eq!(
            (r.spec.id.as_str(), r.model.as_str()),
            ("deepseek", "deepseek-chat")
        );
        // A per-feature model makes anthropic usable again (first in the order).
        cfg.features.insert(
            "ask".into(),
            AiFeatureConfig {
                model: Some("claude-sonnet-5-5".into()),
                ..Default::default()
            },
        );
        let r = route(&cfg, Feature::Ask, &Overrides::default(), &env, &store).unwrap();
        assert_eq!(
            (r.spec.id.as_str(), r.model.as_str()),
            ("anthropic", "claude-sonnet-5-5")
        );
        // A one-shot model override does too.
        let r = route(
            &cfg,
            Feature::Brief,
            &Overrides {
                provider: None,
                model: Some("cli-model".into()),
            },
            &env,
            &store,
        )
        .unwrap();
        assert_eq!(r.spec.id, "anthropic");
        // No credentialed provider has a model: the error names the first credentialed one.
        let env = MapEnv::with(&[("OPENAI_API_KEY", "k"), ("ANTHROPIC_API_KEY", "k")]);
        assert_eq!(
            route(&cfg, Feature::Brief, &Overrides::default(), &env, &store).unwrap_err(),
            RouteError::NoModel {
                provider: "anthropic".into()
            }
        );
        // No credential at all stays NoProvider.
        assert_eq!(
            route(
                &cfg,
                Feature::Brief,
                &Overrides::default(),
                &MapEnv::new(),
                &store
            )
            .unwrap_err(),
            RouteError::NoProvider
        );
    }

    #[test]
    fn missing_model_is_actionable() {
        let mut cfg = AiConfig {
            provider: "openai".into(),
            ..AiConfig::default()
        };
        clear_default(&mut cfg, "openai");
        let err = route(
            &cfg,
            Feature::Ask,
            &Overrides::default(),
            &MapEnv::with(&[("OPENAI_API_KEY", "k")]),
            &MemoryStore::new(),
        )
        .unwrap_err();
        assert_eq!(
            err,
            RouteError::NoModel {
                provider: "openai".into()
            }
        );
        assert!(err.to_string().contains("default_model"));
        assert!(Feature::Plan.structured() && !Feature::Plan.streams());
        assert!(Feature::Brief.streams());
        assert_eq!(Feature::parse("breakdown"), Some(Feature::Breakdown));
    }
}
