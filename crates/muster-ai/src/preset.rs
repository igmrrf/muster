//! Built-in provider presets and `[ai.providers.<id>]` resolution (SPEC §10, §10.2).
//!
//! Seven built-in presets ship with Muster: `anthropic` (Messages API), `gemini` (Generative
//! Language API) and five OpenAI-compatible endpoints (`openai`, `xai`, `deepseek`,
//! `openrouter`, `ollama`). Any `[ai.providers.<id>]` table overrides individual fields of a
//! built-in preset, or defines a custom OpenAI-compatible (or other `kind`) endpoint.
//!
//! Model ids are data, never logic: every cloud preset ships a config-overridable default model
//! ([`DEFAULT_MODELS`]; `anthropic` uses `claude-opus-5-5` per SPEC §10.2). Local `ollama` has
//! none and needs `default_model` (or `ai.model` / a per-feature `model`); routing reports an
//! actionable hint when it is missing.

use muster_core::config::{AiConfig, AiProviderConfig};

use crate::AiError;

/// Wire protocol adapter behind a provider (ADR-0008).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireKind {
    /// Anthropic Messages API.
    Anthropic,
    /// OpenAI Chat Completions API (and compatible servers).
    OpenAiCompat,
    /// Google Generative Language API.
    Gemini,
}

impl WireKind {
    /// Config spelling (`anthropic`, `openai_compat`, `gemini`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::OpenAiCompat => "openai_compat",
            Self::Gemini => "gemini",
        }
    }

    /// Parse a config `kind`.
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "anthropic" => Some(Self::Anthropic),
            "openai_compat" | "openai" => Some(Self::OpenAiCompat),
            "gemini" => Some(Self::Gemini),
            _ => None,
        }
    }
}

/// How requests authenticate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthMode {
    /// API key from env var or the Keychain.
    ApiKey,
    /// Unauthenticated local server (`auth = "none"`).
    None,
}

/// Structured-output mode of an OpenAI-compatible endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StructuredMode {
    /// `response_format: { type: "json_schema", json_schema: {...} }`.
    JsonSchema,
    /// `response_format: { type: "json_object" }` plus the prompt's schema cue.
    JsonObject,
}

impl StructuredMode {
    /// Config spelling.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::JsonSchema => "json_schema",
            Self::JsonObject => "json_object",
        }
    }
}

/// A fully resolved provider definition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderSpec {
    /// Provider id (`anthropic`, `ollama`, or a custom `[ai.providers.<id>]` key).
    pub id: String,
    /// Human-readable name for pills and panels.
    pub display_name: String,
    pub kind: WireKind,
    /// API base URL (no trailing slash).
    pub base_url: String,
    pub auth: AuthMode,
    /// Environment variable holding the key (checked before the Keychain).
    pub env_var: Option<String>,
    /// Default model (`None` = must be configured).
    pub default_model: Option<String>,
    /// Whether usage counts toward the monthly cloud budget.
    pub count_toward_budget: bool,
    pub structured: StructuredMode,
    /// Whether `reasoning_effort` may be sent (OpenAI-compatible only).
    pub supports_reasoning_effort: bool,
    /// `true` for the seven presets shipped with Muster.
    pub builtin: bool,
}

impl ProviderSpec {
    /// `true` when requests leave the machine (base URL is not a loopback host).
    #[must_use]
    pub fn is_external(&self) -> bool {
        !is_loopback_url(&self.base_url)
    }
}

/// Deterministic `ai.provider = "auto"` order across cloud credentials. `ollama` is never part
/// of it (local servers are only used when selected explicitly).
pub const AUTO_ORDER: [&str; 6] = [
    "anthropic",
    "openai",
    "gemini",
    "xai",
    "deepseek",
    "openrouter",
];

/// Ids of every built-in preset, in display order.
pub const BUILTIN_IDS: [&str; 7] = [
    "anthropic",
    "openai",
    "gemini",
    "xai",
    "deepseek",
    "openrouter",
    "ollama",
];

/// The default model of the `anthropic` preset (SPEC §10.2).
pub const ANTHROPIC_DEFAULT_MODEL: &str = "claude-opus-5-5";

/// Default model per cloud preset: each provider's general-purpose model when the defaults were
/// chosen (`claude-opus-5-5` from SPEC §10.2; the others as known in 2025-12). Override with
/// `[ai.providers.<id>] default_model`. `ollama` has no default (SPEC §10.2).
pub const DEFAULT_MODELS: [(&str, &str); 6] = [
    ("anthropic", ANTHROPIC_DEFAULT_MODEL),
    ("openai", "gpt-5.1"),
    ("gemini", "gemini-2.5-pro"),
    ("xai", "grok-4"),
    ("deepseek", "deepseek-chat"),
    ("openrouter", "openrouter/auto"),
];

/// The shipped default model of built-in preset `id`, if any.
#[must_use]
pub fn default_model(id: &str) -> Option<&'static str> {
    DEFAULT_MODELS
        .iter()
        .find(|(p, _)| *p == id)
        .map(|(_, m)| *m)
}

/// Built-in preset `id`, before any `[ai.providers.<id>]` override.
#[must_use]
pub fn builtin(id: &str) -> Option<ProviderSpec> {
    let compat = |id: &str,
                  name: &str,
                  base: &str,
                  env: &str,
                  structured: StructuredMode,
                  reasoning: bool| ProviderSpec {
        id: id.to_owned(),
        display_name: name.to_owned(),
        kind: WireKind::OpenAiCompat,
        base_url: base.to_owned(),
        auth: AuthMode::ApiKey,
        env_var: Some(env.to_owned()),
        default_model: default_model(id).map(str::to_owned),
        count_toward_budget: true,
        structured,
        supports_reasoning_effort: reasoning,
        builtin: true,
    };
    Some(match id {
        "anthropic" => ProviderSpec {
            id: id.to_owned(),
            display_name: "Anthropic".to_owned(),
            kind: WireKind::Anthropic,
            base_url: "https://api.anthropic.com".to_owned(),
            auth: AuthMode::ApiKey,
            env_var: Some("ANTHROPIC_API_KEY".to_owned()),
            default_model: Some(ANTHROPIC_DEFAULT_MODEL.to_owned()),
            count_toward_budget: true,
            structured: StructuredMode::JsonSchema,
            supports_reasoning_effort: false,
            builtin: true,
        },
        "gemini" => ProviderSpec {
            id: id.to_owned(),
            display_name: "Gemini".to_owned(),
            kind: WireKind::Gemini,
            base_url: "https://generativelanguage.googleapis.com".to_owned(),
            auth: AuthMode::ApiKey,
            env_var: Some("GEMINI_API_KEY".to_owned()),
            default_model: default_model(id).map(str::to_owned),
            count_toward_budget: true,
            structured: StructuredMode::JsonSchema,
            supports_reasoning_effort: false,
            builtin: true,
        },
        "openai" => compat(
            id,
            "OpenAI",
            "https://api.openai.com/v1",
            "OPENAI_API_KEY",
            StructuredMode::JsonSchema,
            true,
        ),
        "xai" => compat(
            id,
            "xAI",
            "https://api.x.ai/v1",
            "XAI_API_KEY",
            StructuredMode::JsonSchema,
            false,
        ),
        "deepseek" => compat(
            id,
            "DeepSeek",
            "https://api.deepseek.com",
            "DEEPSEEK_API_KEY",
            StructuredMode::JsonObject,
            false,
        ),
        "openrouter" => compat(
            id,
            "OpenRouter",
            "https://openrouter.ai/api/v1",
            "OPENROUTER_API_KEY",
            StructuredMode::JsonSchema,
            false,
        ),
        "ollama" => ProviderSpec {
            id: id.to_owned(),
            display_name: "Ollama".to_owned(),
            kind: WireKind::OpenAiCompat,
            base_url: "http://localhost:11434/v1".to_owned(),
            auth: AuthMode::None,
            env_var: None,
            default_model: None,
            count_toward_budget: false,
            structured: StructuredMode::JsonObject,
            supports_reasoning_effort: false,
            builtin: true,
        },
        _ => return None,
    })
}

/// Validate a provider id (`[a-z0-9_-]`, 1–32 chars) so it is safe in Keychain keys.
#[must_use]
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 32
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// Resolve provider `id`: a built-in preset with `[ai.providers.<id>]` overrides applied, or a
/// custom endpoint (which needs at least `base_url`; `kind` defaults to `openai_compat`).
pub fn resolve_spec(cfg: &AiConfig, id: &str) -> Result<ProviderSpec, AiError> {
    if !valid_id(id) {
        return Err(AiError::UnknownProvider(id.to_owned()));
    }
    let over = cfg.providers.get(id);
    let base = builtin(id);
    let Some(mut spec) = base.or_else(|| over.map(|o| custom_base(id, o))) else {
        return Err(AiError::UnknownProvider(id.to_owned()));
    };
    if let Some(o) = over {
        apply_override(&mut spec, o)?;
    }
    spec.base_url = spec.base_url.trim_end_matches('/').to_owned();
    if spec.base_url.is_empty() {
        return Err(AiError::Config(format!(
            "[ai.providers.{id}] needs base_url (e.g. \"http://localhost:1234/v1\")"
        )));
    }
    if !(spec.base_url.starts_with("http://") || spec.base_url.starts_with("https://")) {
        return Err(AiError::Config(format!(
            "[ai.providers.{id}] base_url must start with http:// or https://"
        )));
    }
    Ok(spec)
}

fn custom_base(id: &str, o: &AiProviderConfig) -> ProviderSpec {
    let auth_none = o.auth.as_deref() == Some("none");
    ProviderSpec {
        id: id.to_owned(),
        display_name: id.to_owned(),
        kind: WireKind::OpenAiCompat,
        base_url: String::new(),
        auth: if auth_none {
            AuthMode::None
        } else {
            AuthMode::ApiKey
        },
        env_var: None,
        default_model: None,
        count_toward_budget: !auth_none,
        structured: StructuredMode::JsonObject,
        supports_reasoning_effort: false,
        builtin: false,
    }
}

fn apply_override(spec: &mut ProviderSpec, o: &AiProviderConfig) -> Result<(), AiError> {
    let id = spec.id.clone();
    if let Some(kind) = &o.kind {
        spec.kind = WireKind::parse(kind).ok_or_else(|| {
            AiError::Config(format!(
                "[ai.providers.{id}] kind must be anthropic, openai_compat or gemini (got `{kind}`)"
            ))
        })?;
    }
    if let Some(url) = &o.base_url {
        spec.base_url = url.trim().to_owned();
    }
    if let Some(auth) = &o.auth {
        spec.auth = match auth.as_str() {
            "none" => AuthMode::None,
            "api_key" | "bearer" | "key" => AuthMode::ApiKey,
            other => {
                return Err(AiError::Config(format!(
                    "[ai.providers.{id}] auth must be \"api_key\" or \"none\" (got `{other}`)"
                )));
            }
        };
        // Local unauthenticated servers default to staying out of the cloud budget.
        if spec.auth == AuthMode::None && o.count_toward_budget.is_none() {
            spec.count_toward_budget = false;
        }
    }
    if let Some(env) = &o.api_key_env {
        spec.env_var = Some(env.trim().to_owned()).filter(|e| !e.is_empty());
    }
    if let Some(model) = &o.default_model {
        spec.default_model = Some(model.trim().to_owned()).filter(|m| !m.is_empty());
    }
    if let Some(count) = o.count_toward_budget {
        spec.count_toward_budget = count;
    }
    if let Some(mode) = &o.structured_outputs {
        spec.structured = match mode.as_str() {
            "json_schema" => StructuredMode::JsonSchema,
            "json_object" => StructuredMode::JsonObject,
            other => {
                return Err(AiError::Config(format!(
                    "[ai.providers.{id}] structured_outputs must be json_schema or json_object (got `{other}`)"
                )));
            }
        };
    }
    if let Some(r) = o.supports_reasoning_effort {
        spec.supports_reasoning_effort = r;
    }
    Ok(())
}

/// Every provider known to this config: the built-in presets, then custom ids (sorted). Invalid
/// custom entries are reported as errors alongside their id.
#[must_use]
pub fn all_specs(cfg: &AiConfig) -> Vec<(String, Result<ProviderSpec, AiError>)> {
    let mut out: Vec<(String, Result<ProviderSpec, AiError>)> = BUILTIN_IDS
        .iter()
        .map(|id| ((*id).to_owned(), resolve_spec(cfg, id)))
        .collect();
    for id in cfg.providers.keys() {
        if !BUILTIN_IDS.contains(&id.as_str()) {
            out.push((id.clone(), resolve_spec(cfg, id)));
        }
    }
    out
}

/// `true` for `http(s)://localhost`, `127.x.x.x` and `[::1]` URLs.
#[must_use]
pub fn is_loopback_url(url: &str) -> bool {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next().unwrap_or_default()
    } else {
        authority.rsplit_once(':').map_or(authority, |(h, _)| h)
    };
    let host = host.to_ascii_lowercase();
    host == "localhost" || host == "::1" || host.starts_with("127.")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seven_builtins_resolve_with_spec_defaults() {
        let cfg = AiConfig::default();
        for id in BUILTIN_IDS {
            let spec = resolve_spec(&cfg, id).unwrap();
            assert!(spec.builtin);
            assert_eq!(spec.id, id);
        }
        let a = resolve_spec(&cfg, "anthropic").unwrap();
        assert_eq!(a.kind, WireKind::Anthropic);
        assert_eq!(a.default_model.as_deref(), Some("claude-opus-5-5"));
        // Every cloud preset in the auto order ships a default model; ollama does not.
        for id in AUTO_ORDER {
            let spec = resolve_spec(&cfg, id).unwrap();
            assert_eq!(spec.default_model.as_deref(), default_model(id), "{id}");
            assert!(spec.default_model.is_some(), "{id} needs a default model");
        }
        assert_eq!(
            resolve_spec(&cfg, "openai")
                .unwrap()
                .default_model
                .as_deref(),
            Some("gpt-5.1")
        );
        let o = resolve_spec(&cfg, "ollama").unwrap();
        assert_eq!(o.default_model, None);
        assert_eq!(o.auth, AuthMode::None);
        assert!(!o.count_toward_budget);
        assert!(!o.is_external());
        assert_eq!(o.structured, StructuredMode::JsonObject);
        assert!(
            resolve_spec(&cfg, "openai")
                .unwrap()
                .supports_reasoning_effort
        );
        assert!(
            !resolve_spec(&cfg, "deepseek")
                .unwrap()
                .supports_reasoning_effort
        );
        assert_eq!(
            resolve_spec(&cfg, "deepseek").unwrap().structured,
            StructuredMode::JsonObject
        );
        assert_eq!(resolve_spec(&cfg, "gemini").unwrap().kind, WireKind::Gemini);
        assert!(!AUTO_ORDER.contains(&"ollama"));
    }

    #[test]
    fn overrides_and_custom_providers() {
        let mut cfg = AiConfig::default();
        cfg.providers.insert(
            "ollama".into(),
            AiProviderConfig {
                default_model: Some("qwen2.5:14b".into()),
                base_url: Some("http://127.0.0.1:11500/v1/".into()),
                ..Default::default()
            },
        );
        cfg.providers.insert(
            "lmstudio".into(),
            AiProviderConfig {
                base_url: Some("http://localhost:1234/v1".into()),
                auth: Some("none".into()),
                ..Default::default()
            },
        );
        cfg.providers.insert(
            "corp".into(),
            AiProviderConfig {
                base_url: Some("https://llm.example.com/v1".into()),
                api_key_env: Some("CORP_LLM_KEY".into()),
                structured_outputs: Some("json_schema".into()),
                ..Default::default()
            },
        );
        let o = resolve_spec(&cfg, "ollama").unwrap();
        assert_eq!(o.base_url, "http://127.0.0.1:11500/v1");
        assert_eq!(o.default_model.as_deref(), Some("qwen2.5:14b"));
        let lm = resolve_spec(&cfg, "lmstudio").unwrap();
        assert!(!lm.builtin);
        assert_eq!(lm.auth, AuthMode::None);
        assert!(!lm.count_toward_budget);
        let corp = resolve_spec(&cfg, "corp").unwrap();
        assert_eq!(corp.auth, AuthMode::ApiKey);
        assert!(corp.count_toward_budget);
        assert!(corp.is_external());
        assert_eq!(corp.env_var.as_deref(), Some("CORP_LLM_KEY"));
        assert_eq!(corp.structured, StructuredMode::JsonSchema);
        assert!(matches!(
            resolve_spec(&cfg, "nope"),
            Err(AiError::UnknownProvider(_))
        ));
        assert!(matches!(
            resolve_spec(&cfg, "Bad Id"),
            Err(AiError::UnknownProvider(_))
        ));
        cfg.providers.insert(
            "broken".into(),
            AiProviderConfig {
                kind: Some("soap".into()),
                base_url: Some("http://localhost".into()),
                ..Default::default()
            },
        );
        assert!(matches!(
            resolve_spec(&cfg, "broken"),
            Err(AiError::Config(_))
        ));
        cfg.providers
            .insert("nourl".into(), AiProviderConfig::default());
        assert!(matches!(
            resolve_spec(&cfg, "nourl"),
            Err(AiError::Config(_))
        ));
        let ids: Vec<String> = all_specs(&cfg).into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids.len(), 7 + 4);
    }

    #[test]
    fn loopback_detection() {
        assert!(is_loopback_url("http://localhost:11434/v1"));
        assert!(is_loopback_url("http://127.0.0.1:9/v1"));
        assert!(is_loopback_url("http://[::1]:8080"));
        assert!(!is_loopback_url("https://api.example.com/v1"));
        assert!(!is_loopback_url("https://localhost.example.com"));
    }
}
