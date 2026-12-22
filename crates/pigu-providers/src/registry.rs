//! Provider & model configuration loader and runtime dispatcher.
//!
//! Reads `~/.config/pigu/pigu.json` (with read-only fallback to `~/.config/opencode/opencode.json`),
//! environment API keys, and locally detected binaries across the 9 native CLI engines.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use pigu_schema::provider::{
    ModelCapabilities, ModelCost, ModelInfo, ModelLimit, ModelRef, ProviderInfo, ProviderModality,
    ProviderProtocol,
};
use pigu_schema::session::ExternalSourceApp;
use pigu_schema::voice::VoiceModelInfo;
use serde_json::Value;

use crate::anthropic::AnthropicProvider;
use crate::error::{ProviderError, ProviderResult};
use crate::gemini::GeminiProvider;
use crate::multimodal::{detect_model_protocol, normalize_base_url};
use crate::native_cli::{NativeCliProvider, discover_native_clis};
use crate::openai_chat::OpenAiChatProvider;
use crate::openai_responses::OpenAiResponsesProvider;
use crate::types::LlmProvider;

/// Endpoint credentials resolved for one cloud provider.
#[derive(Debug, Clone)]
pub struct CloudEndpointConfig {
    /// Provider ID.
    pub provider_id: String,
    /// Normalized base URL.
    pub base_url: String,
    /// API key (empty allowed for local servers like Ollama).
    pub api_key: String,
    /// Optional forced wire protocol override.
    pub default_protocol: Option<ProviderProtocol>,
    /// Extra static HTTP headers.
    pub headers: BTreeMap<String, String>,
}

/// Thread-safe registry of configured cloud providers, 9 native CLI engines, and test overrides.
#[derive(Clone)]
pub struct ProviderRegistry {
    inner: Arc<RwLock<RegistryState>>,
    client: reqwest::Client,
}

struct RegistryState {
    providers: BTreeMap<String, ProviderInfo>,
    cloud_endpoints: BTreeMap<String, CloudEndpointConfig>,
    native_binaries: BTreeMap<String, (ExternalSourceApp, PathBuf)>,
    default_model: Option<ModelRef>,
    overrides: BTreeMap<String, Arc<dyn LlmProvider>>,
}

/// Builds an HTTP client tuned for multi-step LLM streaming across cloud gateways.
///
/// Evicts idle pooled sockets after 15 seconds (well below typical 30-60s proxy/CDN idle
/// cutoffs) and enables TCP keepalive so long tool executions never hit stale `ECONNRESET` sockets.
fn build_llm_http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(20))
        .pool_idle_timeout(Duration::from_secs(15))
        .pool_max_idle_per_host(4)
        .tcp_keepalive(Duration::from_secs(15))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

impl ProviderRegistry {
    /// Creates an empty registry (useful for isolated unit tests).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            inner: Arc::new(RwLock::new(RegistryState {
                providers: BTreeMap::new(),
                cloud_endpoints: BTreeMap::new(),
                native_binaries: BTreeMap::new(),
                default_model: None,
                overrides: BTreeMap::new(),
            })),
            client: build_llm_http_client(),
        }
    }

    /// Loads cloud providers from `~/.config/pigu/pigu.json` (read-only fallback to
    /// `~/.config/opencode/opencode.json`), environment variables, and locally installed native CLIs.
    #[must_use]
    pub fn load(home_dir: &Path, config_dir: &Path) -> Self {
        let registry = Self::empty();
        let mut state = RegistryState {
            providers: BTreeMap::new(),
            cloud_endpoints: BTreeMap::new(),
            native_binaries: BTreeMap::new(),
            default_model: None,
            overrides: BTreeMap::new(),
        };

        // 1. Seed canonical cloud providers from environment variables.
        seed_env_cloud_providers(&mut state);

        // 2. Overlay user JSON config (`~/.config/pigu/pigu.json`, fallback `~/.config/opencode/opencode.json`).
        let primary_cfg = config_dir.join("pigu.json");
        let legacy_cfg = home_dir
            .join(".config")
            .join("opencode")
            .join("opencode.json");
        if primary_cfg.is_file() {
            overlay_json_config(&mut state, &primary_cfg);
        } else if legacy_cfg.is_file() {
            overlay_json_config(&mut state, &legacy_cfg);
        }

        // 3. Discover installed native CLI binaries across the 9 supported engines.
        for detected in discover_native_clis(home_dir) {
            let pid = detected.engine.as_str().to_owned();
            let label = detected.engine.display_label().to_owned();
            let mut models = BTreeMap::new();
            let default_mid = "default".to_owned();
            models.insert(
                default_mid.clone(),
                ModelInfo {
                    id: default_mid,
                    provider_id: pid.clone(),
                    name: format!("{label} (Native CLI)"),
                    protocol: Some(ProviderProtocol::NativeCli),
                    model_type: "chat".to_owned(),
                    limit: ModelLimit {
                        context: 200_000,
                        input: None,
                        output: 16_384,
                    },
                    cost: ModelCost::default(),
                    capabilities: ModelCapabilities {
                        toolcall: true,
                        reasoning: true,
                        attachment: true,
                        input: vec![ProviderModality::Text, ProviderModality::Image],
                        output: vec![ProviderModality::Text],
                    },
                    variants: vec!["low".into(), "medium".into(), "high".into()],
                    status: "active".to_owned(),
                },
            );
            state
                .native_binaries
                .insert(pid.clone(), (detected.engine, detected.binary_path.clone()));
            state.providers.insert(
                pid.clone(),
                ProviderInfo {
                    id: pid,
                    name: label,
                    source: "native-cli".to_owned(),
                    env: Vec::new(),
                    base_url: None,
                    available: true,
                    binary_path: Some(detected.binary_path.display().to_string()),
                    models,
                },
            );
        }

        // 4. Pick default model if not explicitly configured.
        if state.default_model.is_none() {
            state.default_model = pick_default_model(&state.providers);
        }

        if let Ok(mut guard) = registry.inner.write() {
            *guard = state;
        }
        registry
    }

    /// Registers a custom or mock [`LlmProvider`] implementation under `provider_id` (along with
    /// metadata so `list_providers` / `list_models` expose it cleanly).
    pub fn register_override(&self, info: ProviderInfo, provider: Arc<dyn LlmProvider>) {
        if let Ok(mut guard) = self.inner.write() {
            let pid = info.id.clone();
            if guard.default_model.is_none()
                && let Some(first_model) = info.models.values().next()
            {
                guard.default_model = Some(ModelRef {
                    id: first_model.id.clone(),
                    provider_id: pid.clone(),
                    variant: None,
                });
            }
            guard.providers.insert(pid.clone(), info);
            guard.overrides.insert(pid, provider);
        }
    }

    /// Returns a snapshot list of all known providers.
    #[must_use]
    pub fn list_providers(&self) -> Vec<ProviderInfo> {
        self.inner
            .read()
            .map(|g| g.providers.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns one provider descriptor by ID.
    #[must_use]
    pub fn get_provider(&self, provider_id: &str) -> Option<ProviderInfo> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.providers.get(provider_id).cloned())
    }

    /// Lists all models across providers, optionally filtered by `types` (e.g. `["chat"]`).
    #[must_use]
    pub fn list_models(&self, types_filter: Option<&[String]>) -> Vec<ModelInfo> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        guard
            .providers
            .values()
            .flat_map(|p| p.models.values())
            .filter(|m| {
                types_filter.is_none_or(|allowed| {
                    allowed.is_empty() || allowed.iter().any(|t| t == &m.model_type)
                })
            })
            .cloned()
            .collect()
    }

    /// Returns the default model reference, if any provider is configured or detected.
    #[must_use]
    pub fn default_model(&self) -> Option<ModelRef> {
        self.inner.read().ok().and_then(|g| g.default_model.clone())
    }

    /// Lists available voice transcription models derived from configured `OpenAI`-compatible providers.
    #[must_use]
    pub fn voice_models(&self) -> Vec<VoiceModelInfo> {
        let Ok(guard) = self.inner.read() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for endpoint in guard.cloud_endpoints.values() {
            if matches!(
                endpoint.provider_id.as_str(),
                "openai" | "pigutoken" | "groq" | "custom"
            ) {
                out.push(VoiceModelInfo {
                    id: "whisper-1".to_owned(),
                    provider_id: endpoint.provider_id.clone(),
                    name: format!("Whisper ({})", endpoint.provider_id),
                });
            }
        }
        out
    }

    /// Returns the configured cloud endpoint for voice transcription, if available.
    #[must_use]
    pub fn resolve_voice_endpoint(
        &self,
        preferred_provider: Option<&str>,
    ) -> Option<CloudEndpointConfig> {
        let guard = self.inner.read().ok()?;
        if let Some(pid) = preferred_provider
            && let Some(cfg) = guard.cloud_endpoints.get(pid)
        {
            return Some(cfg.clone());
        }
        for candidate in ["pigutoken", "openai", "groq"] {
            if let Some(cfg) = guard.cloud_endpoints.get(candidate) {
                return Some(cfg.clone());
            }
        }
        guard.cloud_endpoints.values().next().cloned()
    }

    /// Shared HTTP client for auxiliary calls (such as voice transcription).
    #[must_use]
    pub fn http_client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Resolves a concrete [`LlmProvider`] runner for `model_ref`.
    pub fn resolve_provider(&self, model_ref: &ModelRef) -> ProviderResult<Arc<dyn LlmProvider>> {
        let guard = self
            .inner
            .read()
            .map_err(|_| ProviderError::ProviderNotFound(model_ref.provider_id.clone()))?;

        if let Some(custom) = guard.overrides.get(&model_ref.provider_id) {
            return Ok(Arc::clone(custom));
        }

        if let Some((engine, binary_path)) = guard.native_binaries.get(&model_ref.provider_id) {
            return Ok(Arc::new(NativeCliProvider::new(
                *engine,
                binary_path.clone(),
            )));
        }

        if let Some(endpoint) = guard.cloud_endpoints.get(&model_ref.provider_id) {
            let model_protocol = guard
                .providers
                .get(&model_ref.provider_id)
                .and_then(|p| p.models.get(&model_ref.id))
                .and_then(|m| m.protocol)
                .or(endpoint.default_protocol)
                .unwrap_or_else(|| {
                    detect_model_protocol(&model_ref.id, Some(endpoint.base_url.as_str()))
                });

            let runner: Arc<dyn LlmProvider> = match model_protocol {
                ProviderProtocol::Anthropic => Arc::new(AnthropicProvider::new(
                    endpoint.provider_id.clone(),
                    endpoint.base_url.clone(),
                    endpoint.api_key.clone(),
                    endpoint.headers.clone(),
                    self.client.clone(),
                )),
                ProviderProtocol::Gemini => Arc::new(GeminiProvider::new(
                    endpoint.provider_id.clone(),
                    endpoint.base_url.clone(),
                    endpoint.api_key.clone(),
                    endpoint.headers.clone(),
                    self.client.clone(),
                )),
                ProviderProtocol::OpenAiResponses => Arc::new(OpenAiResponsesProvider::new(
                    endpoint.provider_id.clone(),
                    endpoint.base_url.clone(),
                    endpoint.api_key.clone(),
                    endpoint.headers.clone(),
                    self.client.clone(),
                )),
                ProviderProtocol::OpenAiChat | ProviderProtocol::NativeCli => {
                    Arc::new(OpenAiChatProvider::new(
                        endpoint.provider_id.clone(),
                        endpoint.base_url.clone(),
                        endpoint.api_key.clone(),
                        endpoint.headers.clone(),
                        self.client.clone(),
                    ))
                }
            };
            return Ok(runner);
        }

        Err(ProviderError::ProviderNotFound(
            model_ref.provider_id.clone(),
        ))
    }
}

fn seed_env_cloud_providers(state: &mut RegistryState) {
    struct EnvSpec {
        id: &'static str,
        name: &'static str,
        env_keys: &'static [&'static str],
        default_base_url: &'static str,
        default_models: &'static [(&'static str, &'static str, ProviderProtocol)],
    }

    const SPECS: &[EnvSpec] = &[
        EnvSpec {
            id: "pigutoken",
            name: "PiguToken",
            env_keys: &["PIGUTOKEN_API_KEY"],
            default_base_url: "https://api.pigutoken.com/v1",
            default_models: &[
                (
                    "claude-sonnet-4-6",
                    "Claude Sonnet 4.6",
                    ProviderProtocol::Anthropic,
                ),
                ("gpt-5.4", "GPT-5.4", ProviderProtocol::OpenAiResponses),
                ("gemini-2.5-pro", "Gemini 2.5 Pro", ProviderProtocol::Gemini),
                (
                    "deepseek-reasoner",
                    "DeepSeek Reasoner",
                    ProviderProtocol::OpenAiChat,
                ),
            ],
        },
        EnvSpec {
            id: "openai",
            name: "OpenAI",
            env_keys: &["OPENAI_API_KEY"],
            default_base_url: "https://api.openai.com/v1",
            default_models: &[
                ("gpt-5.4", "GPT-5.4", ProviderProtocol::OpenAiResponses),
                ("gpt-4o", "GPT-4o", ProviderProtocol::OpenAiChat),
            ],
        },
        EnvSpec {
            id: "anthropic",
            name: "Anthropic",
            env_keys: &["ANTHROPIC_API_KEY"],
            default_base_url: "https://api.anthropic.com/v1",
            default_models: &[
                (
                    "claude-sonnet-4-6",
                    "Claude Sonnet 4.6",
                    ProviderProtocol::Anthropic,
                ),
                (
                    "claude-opus-4-6",
                    "Claude Opus 4.6",
                    ProviderProtocol::Anthropic,
                ),
            ],
        },
        EnvSpec {
            id: "google",
            name: "Google Gemini",
            env_keys: &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            default_base_url: "https://generativelanguage.googleapis.com/v1beta",
            default_models: &[
                ("gemini-2.5-pro", "Gemini 2.5 Pro", ProviderProtocol::Gemini),
                (
                    "gemini-2.5-flash",
                    "Gemini 2.5 Flash",
                    ProviderProtocol::Gemini,
                ),
            ],
        },
        EnvSpec {
            id: "deepseek",
            name: "DeepSeek",
            env_keys: &["DEEPSEEK_API_KEY"],
            default_base_url: "https://api.deepseek.com/v1",
            default_models: &[
                (
                    "deepseek-chat",
                    "DeepSeek Chat",
                    ProviderProtocol::OpenAiChat,
                ),
                (
                    "deepseek-reasoner",
                    "DeepSeek Reasoner",
                    ProviderProtocol::OpenAiChat,
                ),
            ],
        },
        EnvSpec {
            id: "openrouter",
            name: "OpenRouter",
            env_keys: &["OPENROUTER_API_KEY"],
            default_base_url: "https://openrouter.ai/api/v1",
            default_models: &[(
                "anthropic/claude-sonnet-4",
                "Claude Sonnet 4 (OpenRouter)",
                ProviderProtocol::OpenAiChat,
            )],
        },
    ];

    for spec in SPECS {
        let api_key = spec
            .env_keys
            .iter()
            .find_map(|k| std::env::var(k).ok())
            .filter(|v| !v.trim().is_empty());
        let Some(key) = api_key else {
            continue;
        };

        let mut models = BTreeMap::new();
        for (mid, mname, proto) in spec.default_models {
            models.insert(
                (*mid).to_owned(),
                ModelInfo {
                    id: (*mid).to_owned(),
                    provider_id: spec.id.to_owned(),
                    name: (*mname).to_owned(),
                    protocol: Some(*proto),
                    model_type: "chat".to_owned(),
                    limit: ModelLimit::default(),
                    cost: ModelCost::default(),
                    capabilities: ModelCapabilities::default(),
                    variants: Vec::new(),
                    status: "active".to_owned(),
                },
            );
        }

        state.cloud_endpoints.insert(
            spec.id.to_owned(),
            CloudEndpointConfig {
                provider_id: spec.id.to_owned(),
                base_url: normalize_base_url(spec.default_base_url),
                api_key: key,
                default_protocol: None,
                headers: BTreeMap::new(),
            },
        );
        state.providers.insert(
            spec.id.to_owned(),
            ProviderInfo {
                id: spec.id.to_owned(),
                name: spec.name.to_owned(),
                source: "cloud".to_owned(),
                env: spec.env_keys.iter().map(|s| (*s).to_owned()).collect(),
                base_url: Some(spec.default_base_url.to_owned()),
                available: true,
                binary_path: None,
                models,
            },
        );
    }

    if let Ok(ollama_host) = std::env::var("OLLAMA_HOST")
        && !ollama_host.trim().is_empty()
    {
        let base_url = normalize_base_url(&ollama_host);
        state.cloud_endpoints.insert(
            "ollama".to_owned(),
            CloudEndpointConfig {
                provider_id: "ollama".to_owned(),
                base_url: base_url.clone(),
                api_key: String::new(),
                default_protocol: Some(ProviderProtocol::OpenAiChat),
                headers: BTreeMap::new(),
            },
        );
        let mut models = BTreeMap::new();
        models.insert(
            "llama3.3".to_owned(),
            ModelInfo {
                id: "llama3.3".to_owned(),
                provider_id: "ollama".to_owned(),
                name: "Llama 3.3 (Ollama)".to_owned(),
                protocol: Some(ProviderProtocol::OpenAiChat),
                model_type: "chat".to_owned(),
                limit: ModelLimit::default(),
                cost: ModelCost::default(),
                capabilities: ModelCapabilities::default(),
                variants: Vec::new(),
                status: "active".to_owned(),
            },
        );
        state.providers.insert(
            "ollama".to_owned(),
            ProviderInfo {
                id: "ollama".to_owned(),
                name: "Ollama".to_owned(),
                source: "custom".to_owned(),
                env: vec!["OLLAMA_HOST".to_owned()],
                base_url: Some(base_url),
                available: true,
                binary_path: None,
                models,
            },
        );
    }
}

fn overlay_json_config(state: &mut RegistryState, path: &Path) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return;
    };

    if let Some(model_str) = doc.get("model").and_then(Value::as_str)
        && let Some((pid, mid)) = model_str.split_once('/')
    {
        state.default_model = Some(ModelRef {
            id: mid.to_owned(),
            provider_id: pid.to_owned(),
            variant: None,
        });
    }

    let Some(providers_obj) = doc.get("provider").and_then(Value::as_object) else {
        return;
    };

    for (pid, cfg) in providers_obj {
        let options = cfg.get("options").and_then(Value::as_object);
        let base_url = options
            .and_then(|o| o.get("baseURL").or_else(|| o.get("baseUrl")))
            .and_then(Value::as_str)
            .or_else(|| cfg.get("api").and_then(Value::as_str))
            .map(normalize_base_url)
            .unwrap_or_default();
        let api_key = options
            .and_then(|o| o.get("apiKey"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .unwrap_or_default();

        if base_url.is_empty() && api_key.is_empty() {
            continue;
        }

        let mut headers = BTreeMap::new();
        if let Some(hdr_obj) = options
            .and_then(|o| o.get("headers"))
            .and_then(Value::as_object)
        {
            for (hk, hv) in hdr_obj {
                if let Some(val) = hv.as_str() {
                    headers.insert(hk.clone(), val.to_owned());
                }
            }
        }

        let mut models = BTreeMap::new();
        if let Some(models_obj) = cfg.get("models").and_then(Value::as_object) {
            for (mid, mval) in models_obj {
                let mname = mval
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(mid)
                    .to_owned();
                let proto = detect_model_protocol(mid, (!base_url.is_empty()).then_some(&base_url));
                let context = mval
                    .get("limit")
                    .and_then(|l| l.get("context"))
                    .and_then(Value::as_u64)
                    .unwrap_or(128_000);
                let output = mval
                    .get("limit")
                    .and_then(|l| l.get("output"))
                    .and_then(Value::as_u64)
                    .unwrap_or(8_192);
                models.insert(
                    mid.clone(),
                    ModelInfo {
                        id: mid.clone(),
                        provider_id: pid.clone(),
                        name: mname,
                        protocol: Some(proto),
                        model_type: "chat".to_owned(),
                        limit: ModelLimit {
                            context,
                            input: None,
                            output,
                        },
                        cost: ModelCost::default(),
                        capabilities: ModelCapabilities::default(),
                        variants: Vec::new(),
                        status: "active".to_owned(),
                    },
                );
            }
        }

        let effective_base = if base_url.is_empty() {
            "https://api.openai.com/v1".to_owned()
        } else {
            base_url
        };
        let display_name = cfg
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or(pid)
            .to_owned();

        state.cloud_endpoints.insert(
            pid.clone(),
            CloudEndpointConfig {
                provider_id: pid.clone(),
                base_url: effective_base.clone(),
                api_key,
                default_protocol: None,
                headers,
            },
        );
        state.providers.insert(
            pid.clone(),
            ProviderInfo {
                id: pid.clone(),
                name: display_name,
                source: "custom".to_owned(),
                env: Vec::new(),
                base_url: Some(effective_base),
                available: true,
                binary_path: None,
                models,
            },
        );
    }
}

fn pick_default_model(providers: &BTreeMap<String, ProviderInfo>) -> Option<ModelRef> {
    const PRIORITY: &[&str] = &[
        "pigutoken",
        "anthropic",
        "openai",
        "google",
        "deepseek",
        "openrouter",
        "claude",
        "codex",
        "agy",
        "deepseek-harness",
    ];
    for pid in PRIORITY {
        if let Some(p) = providers.get(*pid)
            && let Some(model) = p.models.values().next()
        {
            return Some(ModelRef {
                id: model.id.clone(),
                provider_id: p.id.clone(),
                variant: None,
            });
        }
    }
    providers.values().find_map(|p| {
        p.models.values().next().map(|m| ModelRef {
            id: m.id.clone(),
            provider_id: p.id.clone(),
            variant: None,
        })
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn loads_custom_provider_from_pigu_json_and_resolves_runner() {
        let dir = TempDir::new().unwrap();
        let cfg_dir = dir.path().join("config");
        std::fs::create_dir_all(&cfg_dir).unwrap();
        std::fs::write(
            cfg_dir.join("pigu.json"),
            r#"{
                "model": "mygw/claude-sonnet-4-6",
                "provider": {
                    "mygw": {
                        "name": "My Gateway",
                        "options": {
                            "baseURL": "https://gateway.example.com/v1",
                            "apiKey": "sk-123"
                        },
                        "models": {
                            "claude-sonnet-4-6": { "name": "Claude Sonnet 4.6" },
                            "gpt-5.4": { "name": "GPT 5.4" }
                        }
                    }
                }
            }"#,
        )
        .unwrap();

        let registry = ProviderRegistry::load(dir.path(), &cfg_dir);
        let gw = registry.get_provider("mygw").unwrap();
        assert_eq!(gw.name, "My Gateway");
        assert_eq!(gw.models.len(), 2);
        assert_eq!(
            registry.default_model().unwrap(),
            ModelRef {
                id: "claude-sonnet-4-6".into(),
                provider_id: "mygw".into(),
                variant: None,
            }
        );

        let runner = registry.resolve_provider(&ModelRef {
            id: "gpt-5.4".into(),
            provider_id: "mygw".into(),
            variant: None,
        });
        assert!(runner.is_ok());
    }
}
