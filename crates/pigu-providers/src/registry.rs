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
use pigu_schema::sdk::SdkProviderConfigInput;
use pigu_schema::session::ExternalSourceApp;
use pigu_schema::voice::VoiceModelInfo;
use serde_json::Value;

use crate::anthropic::AnthropicProvider;
use crate::error::{ProviderError, ProviderResult};
use crate::gemini::GeminiProvider;
use crate::multimodal::{
    EndpointKind, detect_endpoint_kind, detect_model_modality, detect_model_protocol,
    infer_model_reasoning_efforts, is_non_chat_utility_model, model_needs_reasoning_content,
    normalize_base_url, parse_protocol_str, protocol_base_url, read_multimodal_overrides,
    read_protocol_overrides, resolve_chat_input_modalities, resolve_model_limit,
};
use crate::native_cli::{NativeCliProvider, apply_cli_runtime_env, discover_native_clis};
use crate::openai_chat::OpenAiChatProvider;
use crate::openai_responses::OpenAiResponsesProvider;
use crate::proxy::{
    build_direct_llm_client, build_explicit_proxy_llm_client, build_proxy_aware_llm_client,
    detect_system_http_proxy,
};
use crate::types::LlmProvider;

/// Model entry returned by an upstream `/models` discovery endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredModel {
    /// Upstream model identifier.
    pub id: String,
    /// Human-readable model display name.
    pub name: String,
    /// Optional context window size advertised by the provider.
    pub context: Option<u64>,
    /// Optional max output tokens advertised by the provider.
    pub output: Option<u64>,
}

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
    proxy_clients: BTreeMap<String, reqwest::Client>,
    native_binaries: BTreeMap<String, (ExternalSourceApp, PathBuf)>,
    default_model: Option<ModelRef>,
    overrides: BTreeMap<String, Arc<dyn LlmProvider>>,
}

/// Builds an HTTP client tuned for multi-step LLM streaming across cloud gateways.
///
/// Evicts idle pooled sockets after 15 seconds (well below typical 30-60s proxy/CDN idle
/// cutoffs) and enables TCP keepalive so long tool executions never hit stale `ECONNRESET` sockets.
fn build_llm_http_client() -> reqwest::Client {
    build_proxy_aware_llm_client()
}

impl ProviderRegistry {
    /// Creates an empty registry (useful for isolated unit tests).
    #[must_use]
    pub fn empty() -> Self {
        Self {
            inner: Arc::new(RwLock::new(RegistryState {
                providers: BTreeMap::new(),
                cloud_endpoints: BTreeMap::new(),
                proxy_clients: BTreeMap::new(),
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
        Self::load_with_credentials(home_dir, config_dir, &[])
    }

    /// Loads providers from env, persisted DB credentials `(integration_id, api_key, base_url)`,
    /// JSON configs (`pigu.json`/`opencode.json`), protocol/modality overrides, and local native CLIs.
    #[must_use]
    pub fn load_with_credentials(
        home_dir: &Path,
        config_dir: &Path,
        db_credentials: &[(String, String, Option<String>)],
    ) -> Self {
        let registry = Self::empty();
        let state = build_registry_state(home_dir, config_dir, db_credentials);
        if let Ok(mut guard) = registry.inner.write() {
            *guard = state;
        }
        registry
    }

    /// Hot-reloads all providers from disk/env while preserving any registered test overrides.
    pub fn reload(&self, home_dir: &Path, config_dir: &Path) {
        self.reload_with_credentials(home_dir, config_dir, &[]);
    }

    /// Hot-reloads all providers from disk/env/DB credentials while preserving registered overrides
    /// and runtime SDK-configured providers (`source == "sdk"`).
    pub fn reload_with_credentials(
        &self,
        home_dir: &Path,
        config_dir: &Path,
        db_credentials: &[(String, String, Option<String>)],
    ) {
        let mut next = build_registry_state(home_dir, config_dir, db_credentials);
        if let Ok(mut guard) = self.inner.write() {
            for (pid, custom) in &guard.overrides {
                next.overrides.insert(pid.clone(), Arc::clone(custom));
                if let Some(info) = guard.providers.get(pid) {
                    next.providers.insert(pid.clone(), info.clone());
                }
            }
            for (pid, info) in &guard.providers {
                if info.source == "sdk" {
                    next.providers.insert(pid.clone(), info.clone());
                    if let Some(ep) = guard.cloud_endpoints.get(pid) {
                        next.cloud_endpoints.insert(pid.clone(), ep.clone());
                    }
                    if let Some(client) = guard.proxy_clients.get(pid) {
                        next.proxy_clients.insert(pid.clone(), client.clone());
                    }
                }
            }
            if let Some(ref prev_default) = guard.default_model
                && next
                    .providers
                    .get(&prev_default.provider_id)
                    .is_some_and(|p| p.source == "sdk")
            {
                next.default_model = Some(prev_default.clone());
            } else if next.default_model.is_none() {
                next.default_model = pick_default_model(&next.providers);
            }
            *guard = next;
        }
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

    /// Programmatically registers or updates a cloud LLM provider at runtime (used by SDK
    /// `POST /api/sdk/provider` and `provider.configure` RPC) without requiring disk edits.
    pub fn configure_cloud_provider(
        &self,
        input: &SdkProviderConfigInput,
        config_dir: &Path,
    ) -> ProviderResult<ProviderInfo> {
        let pid = input.id.trim().to_owned();
        if pid.is_empty()
            || !pid
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        {
            return Err(ProviderError::NotConfigured {
                provider_id: pid.clone(),
                reason: format!("invalid provider ID `{pid}`: must match [a-zA-Z0-9._-]+"),
            });
        }
        let raw_base = input
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| default_base_url_for_provider_id(&pid))
            .ok_or_else(|| ProviderError::NotConfigured {
                provider_id: pid.clone(),
                reason: format!("missing `baseUrl` for custom provider `{pid}`"),
            })?;
        let base_url = normalize_base_url(&raw_base);
        let inferred_protocol = input
            .protocol
            .unwrap_or_else(|| infer_protocol_for_provider(&pid, &base_url));
        let display_name = input
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| derive_provider_name(&base_url), ToOwned::to_owned);

        let custom_client = match input
            .proxy
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(proxy_url) => Some(build_explicit_proxy_llm_client(proxy_url).map_err(
                |reason| ProviderError::NotConfigured {
                    provider_id: pid.clone(),
                    reason,
                },
            )?),
            None => None,
        };

        let protocol_overrides = read_protocol_overrides(config_dir);
        let modality_overrides = read_multimodal_overrides(config_dir);
        let mut model_ids: Vec<(String, String)> = input
            .models
            .iter()
            .map(|m| m.trim())
            .filter(|m| !m.is_empty())
            .map(|m| (m.to_owned(), m.to_owned()))
            .collect();
        if let Some(def_id) = input
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            && !model_ids.iter().any(|(id, _)| id == def_id)
        {
            model_ids.insert(0, (def_id.to_owned(), def_id.to_owned()));
        }
        if model_ids.is_empty() {
            for item in fallback_models_for_endpoint(&base_url) {
                model_ids.push((item.id, item.name));
            }
        }
        if model_ids.is_empty() {
            let fallback_id = match inferred_protocol {
                ProviderProtocol::Anthropic => "claude-sonnet-4-6",
                ProviderProtocol::Gemini => "gemini-2.5-pro",
                ProviderProtocol::OpenAiResponses | ProviderProtocol::OpenAiChat => "gpt-4o",
                ProviderProtocol::NativeCli => "default",
            };
            model_ids.push((fallback_id.to_owned(), fallback_id.to_owned()));
        }

        let mut models = BTreeMap::new();
        for (mid, mname) in &model_ids {
            models.insert(
                mid.clone(),
                build_cloud_model_info(CloudModelBuildParams {
                    provider_id: &pid,
                    model_id: mid,
                    name: mname,
                    provider_base_url: &base_url,
                    explicit_protocol: input.protocol,
                    explicit_base_url: None,
                    explicit_context: None,
                    explicit_output: None,
                    explicit_variants: Vec::new(),
                    explicit_cost: None,
                    protocol_overrides: &protocol_overrides,
                    modality_overrides: &modality_overrides,
                }),
            );
        }

        let info = ProviderInfo {
            id: pid.clone(),
            name: display_name,
            source: "sdk".to_owned(),
            env: Vec::new(),
            base_url: Some(base_url.clone()),
            available: true,
            binary_path: None,
            models,
        };
        let endpoint = CloudEndpointConfig {
            provider_id: pid.clone(),
            base_url,
            api_key: input.api_key.clone(),
            default_protocol: Some(inferred_protocol),
            headers: BTreeMap::new(),
        };

        let mut guard = self
            .inner
            .write()
            .map_err(|_| ProviderError::NotConfigured {
                provider_id: pid.clone(),
                reason: "provider registry lock poisoned".to_owned(),
            })?;
        guard.overrides.remove(&pid);
        guard.cloud_endpoints.insert(pid.clone(), endpoint);
        if let Some(client) = custom_client {
            guard.proxy_clients.insert(pid.clone(), client);
        } else {
            guard.proxy_clients.remove(&pid);
        }
        guard.providers.insert(pid.clone(), info.clone());
        if let Some(def_mid) = input
            .default_model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            guard.default_model = Some(ModelRef {
                id: def_mid.to_owned(),
                provider_id: pid,
                variant: None,
            });
        } else if guard.default_model.is_none()
            && let Some((first_mid, _)) = model_ids.first()
        {
            guard.default_model = Some(ModelRef {
                id: first_mid.clone(),
                provider_id: pid,
                variant: None,
            });
        }
        Ok(info)
    }

    /// Removes a configured provider from the in-memory registry. Returns `true` if removed.
    #[must_use]
    pub fn remove_provider(&self, provider_id: &str) -> bool {
        let Ok(mut guard) = self.inner.write() else {
            return false;
        };
        let removed_provider = guard.providers.remove(provider_id).is_some();
        let removed_ep = guard.cloud_endpoints.remove(provider_id).is_some();
        let removed_override = guard.overrides.remove(provider_id).is_some();
        guard.proxy_clients.remove(provider_id);
        if guard
            .default_model
            .as_ref()
            .is_some_and(|m| m.provider_id == provider_id)
        {
            guard.default_model = pick_default_model(&guard.providers);
        }
        removed_provider || removed_ep || removed_override
    }
}

fn default_base_url_for_provider_id(pid: &str) -> Option<String> {
    match pid.trim().to_ascii_lowercase().as_str() {
        "openai" => Some("https://api.openai.com/v1".to_owned()),
        "anthropic" => Some("https://api.anthropic.com/v1".to_owned()),
        "gemini" | "google" => Some("https://generativelanguage.googleapis.com/v1beta".to_owned()),
        "deepseek" => Some("https://api.deepseek.com/v1".to_owned()),
        "pigutoken" => Some("https://api.pigutoken.com/v1".to_owned()),
        "openrouter" => Some("https://openrouter.ai/api/v1".to_owned()),
        "xai" | "grok" => Some("https://api.x.ai/v1".to_owned()),
        "groq" => Some("https://api.groq.com/openai/v1".to_owned()),
        "ollama" => Some("http://127.0.0.1:11434/v1".to_owned()),
        _ => None,
    }
}

fn infer_protocol_for_provider(pid: &str, base_url: &str) -> ProviderProtocol {
    let id_lower = pid.trim().to_ascii_lowercase();
    let url_lower = base_url.trim().to_ascii_lowercase();
    if id_lower == "anthropic" || url_lower.contains("api.anthropic.com") {
        ProviderProtocol::Anthropic
    } else if id_lower == "gemini"
        || id_lower == "google"
        || url_lower.contains("generativelanguage.googleapis.com")
    {
        ProviderProtocol::Gemini
    } else {
        ProviderProtocol::OpenAiChat
    }
}

impl ProviderRegistry {
    /// Returns a snapshot list of all known providers.
    #[must_use]
    pub fn list_providers(&self) -> Vec<ProviderInfo> {
        self.inner
            .read()
            .map(|g| g.providers.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Returns one provider descriptor by ID (falling back to native CLI aliases like `agy` or `local:agy`).
    #[must_use]
    pub fn get_provider(&self, provider_id: &str) -> Option<ProviderInfo> {
        let guard = self.inner.read().ok()?;
        if let Some(found) = guard.providers.get(provider_id) {
            return Some(found.clone());
        }
        let slug = provider_id
            .strip_prefix("local:")
            .or_else(|| provider_id.strip_prefix("local/"))
            .unwrap_or(provider_id);
        let engine = ExternalSourceApp::from_slug(slug)?;
        let (_, binary_path) = guard.native_binaries.get(engine.as_str())?;
        let pid = engine.as_str().to_owned();
        let label = engine.display_label().to_owned();
        let mut models = BTreeMap::new();
        if let Some(local) = guard.providers.get("local") {
            let prefix = format!("{pid}/");
            for (mid, model) in &local.models {
                if mid == &pid || mid.starts_with(&prefix) {
                    models.insert(mid.clone(), model.clone());
                }
            }
        }
        Some(ProviderInfo {
            id: pid,
            name: label,
            source: "native-cli".to_owned(),
            env: Vec::new(),
            base_url: None,
            available: true,
            binary_path: Some(binary_path.display().to_string()),
            models,
        })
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

    /// Shared HTTP client for auxiliary calls (such as voice transcription and model discovery).
    #[must_use]
    pub fn http_client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Returns the configured cloud endpoint credentials for `provider_id`, if registered.
    #[must_use]
    pub fn cloud_endpoint(&self, provider_id: &str) -> Option<CloudEndpointConfig> {
        self.inner
            .read()
            .ok()
            .and_then(|g| g.cloud_endpoints.get(provider_id).cloned())
    }

    /// Returns a snapshot of all configured cloud endpoints for background model hydration.
    #[must_use]
    pub fn cloud_endpoints_snapshot(&self) -> Vec<CloudEndpointConfig> {
        self.inner
            .read()
            .map(|g| g.cloud_endpoints.values().cloned().collect())
            .unwrap_or_default()
    }

    /// Merges dynamically discovered remote models into an active cloud provider in memory
    /// (preserving overrides and returning `true` when the model catalog expanded).
    #[must_use]
    pub fn merge_discovered_models(
        &self,
        provider_id: &str,
        config_dir: &Path,
        discovered: &[DiscoveredModel],
    ) -> bool {
        if discovered.is_empty() {
            return false;
        }
        let protocol_overrides = read_protocol_overrides(config_dir);
        let modality_overrides = read_multimodal_overrides(config_dir);
        let Ok(mut guard) = self.inner.write() else {
            return false;
        };
        let Some(base_url) = guard
            .cloud_endpoints
            .get(provider_id)
            .map(|ep| ep.base_url.clone())
        else {
            return false;
        };
        let Some(provider) = guard.providers.get_mut(provider_id) else {
            return false;
        };
        let mut changed = false;
        for item in discovered {
            if is_non_chat_utility_model(&item.id) || provider.models.contains_key(&item.id) {
                continue;
            }
            provider.models.insert(
                item.id.clone(),
                build_cloud_model_info(CloudModelBuildParams {
                    provider_id,
                    model_id: &item.id,
                    name: &item.name,
                    provider_base_url: &base_url,
                    explicit_protocol: None,
                    explicit_base_url: None,
                    explicit_context: item.context,
                    explicit_output: item.output,
                    explicit_variants: Vec::new(),
                    explicit_cost: None,
                    protocol_overrides: &protocol_overrides,
                    modality_overrides: &modality_overrides,
                }),
            );
            changed = true;
        }
        changed
    }

    /// Resolves the native CLI engine and binary path if `model_ref` targets a local native CLI.
    #[must_use]
    pub fn resolve_native_engine(
        &self,
        model_ref: &ModelRef,
    ) -> Option<(pigu_schema::session::ExternalSourceApp, PathBuf)> {
        let guard = self.inner.read().ok()?;
        if let Some((engine, binary_path)) = guard.native_binaries.get(&model_ref.provider_id) {
            return Some((*engine, binary_path.clone()));
        }
        let alias_engine = resolve_native_alias_engine(model_ref);
        let engine = alias_engine?;
        let (_, binary_path) = guard.native_binaries.get(engine.as_str())?;
        Some((engine, binary_path.clone()))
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

        // Handle frontend / legacy `{ providerID: "local" | "native-cli" | "local:agy", id: "agy/..." }`
        // as well as provider aliases like `"antigravity"` -> `"agy"` or `"dsh"` -> `"deepseek-harness"`.
        if let Some(engine) = resolve_native_alias_engine(model_ref) {
            if let Some((_, binary_path)) = guard.native_binaries.get(engine.as_str()) {
                return Ok(Arc::new(NativeCliProvider::new(
                    engine,
                    binary_path.clone(),
                )));
            }
            return Err(ProviderError::NotConfigured {
                provider_id: format!("local/{}", engine.as_str()),
                reason: format!(
                    "native CLI `{}` is not installed or not found on PATH",
                    engine.display_label()
                ),
            });
        }

        if let Some(endpoint) = guard.cloud_endpoints.get(&model_ref.provider_id) {
            let matched_model = guard
                .providers
                .get(&model_ref.provider_id)
                .and_then(|p| p.models.get(&model_ref.id));
            let model_protocol = matched_model
                .and_then(|m| m.protocol)
                .or(endpoint.default_protocol)
                .unwrap_or_else(|| {
                    detect_model_protocol(&model_ref.id, Some(endpoint.base_url.as_str()))
                });
            let effective_base_url = matched_model
                .and_then(|m| m.base_url.as_deref())
                .filter(|s| !s.trim().is_empty())
                .map_or_else(
                    || protocol_base_url(&endpoint.base_url, model_protocol),
                    ToOwned::to_owned,
                );

            let http_client = guard
                .proxy_clients
                .get(&model_ref.provider_id)
                .cloned()
                .unwrap_or_else(|| self.client.clone());

            let runner: Arc<dyn LlmProvider> = match model_protocol {
                ProviderProtocol::Anthropic => Arc::new(AnthropicProvider::new(
                    endpoint.provider_id.clone(),
                    effective_base_url,
                    endpoint.api_key.clone(),
                    endpoint.headers.clone(),
                    http_client,
                )),
                ProviderProtocol::Gemini => Arc::new(GeminiProvider::new(
                    endpoint.provider_id.clone(),
                    effective_base_url,
                    endpoint.api_key.clone(),
                    endpoint.headers.clone(),
                    http_client,
                )),
                ProviderProtocol::OpenAiResponses => Arc::new(OpenAiResponsesProvider::new(
                    endpoint.provider_id.clone(),
                    effective_base_url,
                    endpoint.api_key.clone(),
                    endpoint.headers.clone(),
                    http_client,
                )),
                ProviderProtocol::OpenAiChat | ProviderProtocol::NativeCli => {
                    Arc::new(OpenAiChatProvider::new(
                        endpoint.provider_id.clone(),
                        effective_base_url,
                        endpoint.api_key.clone(),
                        endpoint.headers.clone(),
                        http_client,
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

/// Strips JSONC `//` line comments, `/* ... */` block comments, and trailing commas before `}` or `]`.
#[must_use]
pub fn strip_jsonc(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut no_comments = String::with_capacity(len);
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < len {
        let ch = bytes[i];
        if in_string {
            if let Some(c) = raw[i..].chars().next() {
                no_comments.push(c);
                i += c.len_utf8();
                if escaped {
                    escaped = false;
                } else if c == '\\' {
                    escaped = true;
                } else if c == '"' {
                    in_string = false;
                }
            } else {
                break;
            }
            continue;
        }
        if ch == b'"' {
            in_string = true;
            no_comments.push('"');
            i += 1;
            continue;
        }
        if ch == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if ch == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            if i + 1 < len {
                i += 2;
            }
            continue;
        }
        if let Some(c) = raw[i..].chars().next() {
            no_comments.push(c);
            i += c.len_utf8();
        } else {
            break;
        }
    }

    // Remove trailing commas before `}` or `]` outside strings.
    let chars: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(no_comments.len());
    let mut in_str = false;
    let mut esc = false;
    let mut idx = 0;
    while idx < chars.len() {
        let c = chars[idx];
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            idx += 1;
            continue;
        }
        if c == '"' {
            in_str = true;
            out.push(c);
            idx += 1;
            continue;
        }
        if c == ',' {
            let mut look = idx + 1;
            while look < chars.len() && chars[look].is_whitespace() {
                look += 1;
            }
            if look < chars.len() && matches!(chars[look], '}' | ']') {
                idx += 1;
                continue;
            }
        }
        out.push(c);
        idx += 1;
    }
    out
}

fn expand_env_placeholders(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("{env:") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 5..];
        if let Some(end) = after.find('}') {
            let var_name = after[..end].trim();
            if let Ok(val) = std::env::var(var_name) {
                out.push_str(&val);
            }
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Estimates reference USD-per-1M-token pricing when explicit model pricing is absent.
#[must_use]
pub fn infer_model_cost(model_id: &str) -> ModelCost {
    let lower = model_id.trim().to_ascii_lowercase();
    let short = lower.rsplit('/').next().unwrap_or(&lower);
    if short.contains("claude-opus") {
        return ModelCost {
            input: 15.0,
            output: 75.0,
            cache_read: 1.5,
            cache_write: 18.75,
        };
    }
    if short.contains("claude-sonnet")
        || short.contains("claude-3.7")
        || short.contains("claude-3-7")
    {
        return ModelCost {
            input: 3.0,
            output: 15.0,
            cache_read: 0.3,
            cache_write: 3.75,
        };
    }
    if short.contains("claude-haiku") {
        return ModelCost {
            input: 0.8,
            output: 4.0,
            cache_read: 0.08,
            cache_write: 1.0,
        };
    }
    if short.starts_with("gpt-5") || short.contains("codex") {
        return ModelCost {
            input: 2.5,
            output: 10.0,
            cache_read: 0.25,
            cache_write: 0.0,
        };
    }
    if short.starts_with("gpt-4o-mini") || short.starts_with("gpt-4.1-mini") {
        return ModelCost {
            input: 0.4,
            output: 1.6,
            cache_read: 0.1,
            cache_write: 0.0,
        };
    }
    if short.starts_with("gpt-4") || short.starts_with("o1") || short.starts_with("o3") {
        return ModelCost {
            input: 2.0,
            output: 8.0,
            cache_read: 0.5,
            cache_write: 0.0,
        };
    }
    if short.starts_with("o4-mini") {
        return ModelCost {
            input: 1.1,
            output: 4.4,
            cache_read: 0.275,
            cache_write: 0.0,
        };
    }
    if short.contains("gemini") && short.contains("flash") {
        return ModelCost {
            input: 0.3,
            output: 2.5,
            cache_read: 0.075,
            cache_write: 0.0,
        };
    }
    if short.contains("gemini") {
        return ModelCost {
            input: 1.25,
            output: 10.0,
            cache_read: 0.31,
            cache_write: 0.0,
        };
    }
    if short.contains("deepseek-reasoner") || short.contains("deepseek-r1") {
        return ModelCost {
            input: 0.55,
            output: 2.19,
            cache_read: 0.14,
            cache_write: 0.0,
        };
    }
    if short.contains("deepseek") {
        return ModelCost {
            input: 0.27,
            output: 1.1,
            cache_read: 0.07,
            cache_write: 0.0,
        };
    }
    if short.contains("grok-4") || short.contains("grok-3") {
        return ModelCost {
            input: 3.0,
            output: 15.0,
            cache_read: 0.75,
            cache_write: 0.0,
        };
    }
    ModelCost::default()
}

struct CloudModelBuildParams<'a> {
    provider_id: &'a str,
    model_id: &'a str,
    name: &'a str,
    provider_base_url: &'a str,
    explicit_protocol: Option<ProviderProtocol>,
    explicit_base_url: Option<&'a str>,
    explicit_context: Option<u64>,
    explicit_output: Option<u64>,
    explicit_variants: Vec<String>,
    explicit_cost: Option<ModelCost>,
    protocol_overrides: &'a BTreeMap<String, ProviderProtocol>,
    modality_overrides: &'a BTreeMap<String, ProviderModality>,
}

fn build_cloud_model_info(params: CloudModelBuildParams<'_>) -> ModelInfo {
    let key = format!("{}/{}", params.provider_id, params.model_id);
    let protocol = params
        .protocol_overrides
        .get(&key)
        .copied()
        .or(params.explicit_protocol)
        .unwrap_or_else(|| {
            detect_model_protocol(
                params.model_id,
                (!params.provider_base_url.is_empty()).then_some(params.provider_base_url),
            )
        });
    let modality = params
        .modality_overrides
        .get(&key)
        .copied()
        .unwrap_or_else(|| detect_model_modality(params.model_id));
    let variants = if !params.explicit_variants.is_empty() {
        params.explicit_variants
    } else if modality == ProviderModality::Text {
        infer_model_reasoning_efforts(params.model_id)
    } else {
        Vec::new()
    };
    let reasoning = !variants.is_empty() || model_needs_reasoning_content(params.model_id);
    let input = resolve_chat_input_modalities(params.model_id, protocol);
    let limit = resolve_model_limit(
        params.model_id,
        protocol,
        params.explicit_context,
        params.explicit_output,
    );
    let cost = params
        .explicit_cost
        .unwrap_or_else(|| infer_model_cost(params.model_id));
    let base_url = params
        .explicit_base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(normalize_base_url)
        .or_else(|| {
            (!params.provider_base_url.is_empty())
                .then(|| protocol_base_url(params.provider_base_url, protocol))
        });

    ModelInfo {
        id: params.model_id.to_owned(),
        provider_id: params.provider_id.to_owned(),
        name: params.name.to_owned(),
        protocol: Some(protocol),
        model_type: "chat".to_owned(),
        limit,
        cost,
        capabilities: ModelCapabilities {
            toolcall: modality == ProviderModality::Text,
            reasoning,
            attachment: true,
            input,
            output: vec![ProviderModality::Text],
        },
        variants,
        status: "active".to_owned(),
        base_url,
        modality: Some(modality),
    }
}

fn build_registry_state(
    home_dir: &Path,
    config_dir: &Path,
    db_credentials: &[(String, String, Option<String>)],
) -> RegistryState {
    let protocol_overrides = read_protocol_overrides(config_dir);
    let modality_overrides = read_multimodal_overrides(config_dir);

    let mut state = RegistryState {
        providers: BTreeMap::new(),
        cloud_endpoints: BTreeMap::new(),
        proxy_clients: BTreeMap::new(),
        native_binaries: BTreeMap::new(),
        default_model: None,
        overrides: BTreeMap::new(),
    };

    // 1. Seed canonical cloud providers from environment variables.
    seed_env_cloud_providers(&mut state, &protocol_overrides, &modality_overrides);

    // 2. Overlay persisted DB credentials so API keys saved via Settings activate immediately.
    overlay_db_credentials(
        &mut state,
        db_credentials,
        &protocol_overrides,
        &modality_overrides,
    );

    // 3. Overlay user JSON config (`~/.config/pigu/pigu.json`, fallback `~/.config/pigu/opencode.json`,
    //    then read-only `~/.config/opencode/opencode.json`).
    let primary_cfg = config_dir.join("pigu.json");
    let pigu_compat_cfg = config_dir.join("opencode.json");
    let legacy_cfg = home_dir
        .join(".config")
        .join("opencode")
        .join("opencode.json");
    if primary_cfg.is_file() {
        overlay_json_config(
            &mut state,
            &primary_cfg,
            &protocol_overrides,
            &modality_overrides,
        );
    } else if pigu_compat_cfg.is_file() {
        overlay_json_config(
            &mut state,
            &pigu_compat_cfg,
            &protocol_overrides,
            &modality_overrides,
        );
    } else if legacy_cfg.is_file() {
        overlay_json_config(
            &mut state,
            &legacy_cfg,
            &protocol_overrides,
            &modality_overrides,
        );
    }

    // 3b. Read-only compatibility with cc-switch / CLI API-key configs (`~/.codex/auth.json`,
    //     `~/.claude/settings*.json`, `~/.gemini/.env`) when not already configured in Pigu.
    seed_cli_external_api_keys(
        &mut state,
        home_dir,
        &protocol_overrides,
        &modality_overrides,
    );

    // 4. Discover installed native CLI binaries across the 9 supported engines.
    let mut local_models = BTreeMap::new();
    for detected in discover_native_clis(home_dir) {
        let pid = detected.engine.as_str().to_owned();
        let label = detected.engine.display_label().to_owned();
        state
            .native_binaries
            .insert(pid.clone(), (detected.engine, detected.binary_path.clone()));
        let sub_models = discover_local_cli_submodels(home_dir, detected.engine, &state.providers);
        if sub_models.is_empty() {
            local_models.insert(
                pid.clone(),
                build_local_cli_model_info(
                    pid,
                    format!("{label} (Default)"),
                    vec!["low".into(), "medium".into(), "high".into()],
                ),
            );
        } else {
            for (sub_id, display_name, variants) in sub_models {
                let full_id = format!("{pid}/{sub_id}");
                local_models.insert(
                    full_id.clone(),
                    build_local_cli_model_info(full_id, display_name, variants),
                );
            }
        }
    }
    if !local_models.is_empty() {
        state.providers.insert(
            "local".to_owned(),
            ProviderInfo {
                id: "local".to_owned(),
                name: "Local CLI".to_owned(),
                source: "native-cli".to_owned(),
                env: Vec::new(),
                base_url: None,
                available: true,
                binary_path: None,
                models: local_models,
            },
        );
    }

    // 5. Pick default model if not explicitly configured.
    if state.default_model.is_none() {
        state.default_model = pick_default_model(&state.providers);
    }

    state
}

struct CanonicalProviderSpec {
    id: &'static str,
    name: &'static str,
    env_keys: &'static [&'static str],
    default_base_url: &'static str,
    default_models: &'static [(&'static str, &'static str, ProviderProtocol)],
}

const CANONICAL_CLOUD_SPECS: &[CanonicalProviderSpec] = &[
    CanonicalProviderSpec {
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
            (
                "claude-opus-4-6",
                "Claude Opus 4.6",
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
    CanonicalProviderSpec {
        id: "openai",
        name: "OpenAI",
        env_keys: &["OPENAI_API_KEY"],
        default_base_url: "https://api.openai.com/v1",
        default_models: &[
            ("gpt-5.4", "GPT-5.4", ProviderProtocol::OpenAiResponses),
            ("gpt-4.1", "GPT-4.1", ProviderProtocol::OpenAiChat),
            ("gpt-4o", "GPT-4o", ProviderProtocol::OpenAiChat),
            ("o4-mini", "o4-mini", ProviderProtocol::OpenAiResponses),
        ],
    },
    CanonicalProviderSpec {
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
            (
                "claude-haiku-4-5",
                "Claude Haiku 4.5",
                ProviderProtocol::Anthropic,
            ),
        ],
    },
    CanonicalProviderSpec {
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
    CanonicalProviderSpec {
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
    CanonicalProviderSpec {
        id: "openrouter",
        name: "OpenRouter",
        env_keys: &["OPENROUTER_API_KEY"],
        default_base_url: "https://openrouter.ai/api/v1",
        default_models: &[
            (
                "anthropic/claude-sonnet-4.6",
                "Claude Sonnet 4.6 (OpenRouter)",
                ProviderProtocol::OpenAiChat,
            ),
            (
                "openai/gpt-5.4",
                "GPT-5.4 (OpenRouter)",
                ProviderProtocol::OpenAiChat,
            ),
        ],
    },
];

fn insert_canonical_provider(
    state: &mut RegistryState,
    spec: &CanonicalProviderSpec,
    api_key: String,
    custom_base_url: Option<&str>,
    protocol_overrides: &BTreeMap<String, ProviderProtocol>,
    modality_overrides: &BTreeMap<String, ProviderModality>,
) {
    let base_url = custom_base_url
        .map(normalize_base_url)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| normalize_base_url(spec.default_base_url));
    let mut models = BTreeMap::new();
    for (mid, mname, proto) in spec.default_models {
        models.insert(
            (*mid).to_owned(),
            build_cloud_model_info(CloudModelBuildParams {
                provider_id: spec.id,
                model_id: mid,
                name: mname,
                provider_base_url: &base_url,
                explicit_protocol: Some(*proto),
                explicit_base_url: None,
                explicit_context: None,
                explicit_output: None,
                explicit_variants: Vec::new(),
                explicit_cost: None,
                protocol_overrides,
                modality_overrides,
            }),
        );
    }
    state.cloud_endpoints.insert(
        spec.id.to_owned(),
        CloudEndpointConfig {
            provider_id: spec.id.to_owned(),
            base_url: base_url.clone(),
            api_key,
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
            base_url: Some(base_url),
            available: true,
            binary_path: None,
            models,
        },
    );
}

fn seed_env_cloud_providers(
    state: &mut RegistryState,
    protocol_overrides: &BTreeMap<String, ProviderProtocol>,
    modality_overrides: &BTreeMap<String, ProviderModality>,
) {
    for spec in CANONICAL_CLOUD_SPECS {
        let api_key = spec
            .env_keys
            .iter()
            .find_map(|k| std::env::var(k).ok())
            .filter(|v| !v.trim().is_empty());
        let Some(key) = api_key else {
            continue;
        };
        insert_canonical_provider(
            state,
            spec,
            key,
            None,
            protocol_overrides,
            modality_overrides,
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
            build_cloud_model_info(CloudModelBuildParams {
                provider_id: "ollama",
                model_id: "llama3.3",
                name: "Llama 3.3 (Ollama)",
                provider_base_url: &base_url,
                explicit_protocol: Some(ProviderProtocol::OpenAiChat),
                explicit_base_url: None,
                explicit_context: None,
                explicit_output: None,
                explicit_variants: Vec::new(),
                explicit_cost: Some(ModelCost::default()),
                protocol_overrides,
                modality_overrides,
            }),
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

fn overlay_db_credentials(
    state: &mut RegistryState,
    db_credentials: &[(String, String, Option<String>)],
    protocol_overrides: &BTreeMap<String, ProviderProtocol>,
    modality_overrides: &BTreeMap<String, ProviderModality>,
) {
    for (integration_id, api_key, base_url_opt) in db_credentials {
        let pid = integration_id.trim();
        let key = api_key.trim();
        if pid.is_empty() || pid == "pigu" || key.is_empty() || key == "__delete__" {
            continue;
        }
        if let Some(spec) = CANONICAL_CLOUD_SPECS.iter().find(|s| s.id == pid) {
            insert_canonical_provider(
                state,
                spec,
                key.to_owned(),
                base_url_opt.as_deref(),
                protocol_overrides,
                modality_overrides,
            );
            continue;
        }
        if let Some(endpoint) = state.cloud_endpoints.get_mut(pid) {
            key.clone_into(&mut endpoint.api_key);
            if let Some(url) = base_url_opt.as_deref().map(normalize_base_url)
                && !url.is_empty()
            {
                endpoint.base_url.clone_from(&url);
                if let Some(p) = state.providers.get_mut(pid) {
                    p.base_url = Some(url);
                }
            }
            continue;
        }
        if let Some(url) = base_url_opt.as_deref().map(normalize_base_url)
            && !url.is_empty()
        {
            let mut models = BTreeMap::new();
            for item in fallback_models_for_endpoint(&url) {
                models.insert(
                    item.id.clone(),
                    build_cloud_model_info(CloudModelBuildParams {
                        provider_id: pid,
                        model_id: &item.id,
                        name: &item.name,
                        provider_base_url: &url,
                        explicit_protocol: None,
                        explicit_base_url: None,
                        explicit_context: item.context,
                        explicit_output: item.output,
                        explicit_variants: Vec::new(),
                        explicit_cost: None,
                        protocol_overrides,
                        modality_overrides,
                    }),
                );
            }
            let display = derive_provider_name(&url);
            state.cloud_endpoints.insert(
                pid.to_owned(),
                CloudEndpointConfig {
                    provider_id: pid.to_owned(),
                    base_url: url.clone(),
                    api_key: key.to_owned(),
                    default_protocol: None,
                    headers: BTreeMap::new(),
                },
            );
            state.providers.insert(
                pid.to_owned(),
                ProviderInfo {
                    id: pid.to_owned(),
                    name: display,
                    source: "custom".to_owned(),
                    env: Vec::new(),
                    base_url: Some(url),
                    available: true,
                    binary_path: None,
                    models,
                },
            );
        }
    }
}

fn overlay_json_config(
    state: &mut RegistryState,
    path: &Path,
    protocol_overrides: &BTreeMap<String, ProviderProtocol>,
    modality_overrides: &BTreeMap<String, ProviderModality>,
) {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return;
    };
    let cleaned = strip_jsonc(&raw);
    let Ok(doc) = serde_json::from_str::<Value>(&cleaned) else {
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

    let mut merged_providers: Vec<(&String, &Value)> = Vec::new();
    if let Some(obj) = doc.get("provider").and_then(Value::as_object) {
        merged_providers.extend(obj.iter());
    }
    if let Some(obj) = doc.get("providers").and_then(Value::as_object) {
        merged_providers.extend(obj.iter());
    }

    for (pid, cfg) in merged_providers {
        let options = cfg
            .get("options")
            .or_else(|| cfg.get("settings"))
            .and_then(Value::as_object);
        let base_url = options
            .and_then(|o| o.get("baseURL").or_else(|| o.get("baseUrl")))
            .and_then(Value::as_str)
            .or_else(|| cfg.get("api").and_then(Value::as_str))
            .map(expand_env_placeholders)
            .map(|s| normalize_base_url(&s))
            .unwrap_or_default();
        let api_key = options
            .and_then(|o| o.get("apiKey"))
            .and_then(Value::as_str)
            .map(expand_env_placeholders)
            .unwrap_or_default();

        let existing_endpoint = state.cloud_endpoints.get(pid).cloned();
        let effective_base = if !base_url.is_empty() {
            base_url
        } else if let Some(ep) = &existing_endpoint {
            ep.base_url.clone()
        } else {
            String::new()
        };
        let effective_key = if !api_key.is_empty() {
            api_key
        } else if let Some(ep) = &existing_endpoint {
            ep.api_key.clone()
        } else {
            String::new()
        };

        if effective_base.is_empty() && effective_key.is_empty() {
            continue;
        }
        let effective_base = if effective_base.is_empty() {
            "https://api.openai.com/v1".to_owned()
        } else {
            effective_base
        };

        let mut headers = existing_endpoint
            .as_ref()
            .map(|ep| ep.headers.clone())
            .unwrap_or_default();
        if let Some(hdr_obj) = options
            .and_then(|o| o.get("headers"))
            .or_else(|| cfg.get("headers"))
            .and_then(Value::as_object)
        {
            for (hk, hv) in hdr_obj {
                if let Some(val) = hv.as_str() {
                    headers.insert(hk.clone(), expand_env_placeholders(val));
                }
            }
        }

        let mut models = BTreeMap::new();
        if let Some(models_obj) = cfg.get("models").and_then(Value::as_object) {
            for (mid, mval) in models_obj {
                if is_non_chat_utility_model(mid) {
                    continue;
                }
                let mname = mval
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or(mid)
                    .to_owned();
                let explicit_protocol = mval
                    .get("settings")
                    .and_then(|s| s.get("piguProtocol"))
                    .and_then(Value::as_str)
                    .and_then(parse_protocol_str)
                    .or_else(|| {
                        mval.get("package")
                            .and_then(Value::as_str)
                            .and_then(parse_protocol_str)
                    })
                    .or_else(|| {
                        mval.get("provider")
                            .and_then(|p| p.get("npm"))
                            .and_then(Value::as_str)
                            .and_then(parse_protocol_str)
                    });
                let explicit_base_url = mval
                    .get("settings")
                    .and_then(|s| s.get("baseURL"))
                    .and_then(Value::as_str)
                    .or_else(|| {
                        mval.get("provider")
                            .and_then(|p| p.get("api"))
                            .and_then(Value::as_str)
                    });
                let explicit_context = mval
                    .get("limit")
                    .and_then(|l| l.get("context"))
                    .and_then(Value::as_u64);
                let explicit_output = mval
                    .get("limit")
                    .and_then(|l| l.get("output"))
                    .and_then(Value::as_u64);
                let explicit_variants: Vec<String> = mval
                    .get("variants")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|item| {
                                item.as_str()
                                    .or_else(|| item.get("id").and_then(Value::as_str))
                                    .map(ToOwned::to_owned)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                let explicit_cost = mval.get("cost").and_then(|c| {
                    let obj = c.as_object().or_else(|| {
                        c.as_array()
                            .and_then(|a| a.first())
                            .and_then(Value::as_object)
                    })?;
                    let input = obj.get("input").and_then(Value::as_f64)?;
                    let output = obj.get("output").and_then(Value::as_f64)?;
                    let cache_read = obj
                        .get("cache")
                        .and_then(|cc| cc.get("read"))
                        .or_else(|| obj.get("cacheRead"))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    let cache_write = obj
                        .get("cache")
                        .and_then(|cc| cc.get("write"))
                        .or_else(|| obj.get("cacheWrite"))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0);
                    Some(ModelCost {
                        input,
                        output,
                        cache_read,
                        cache_write,
                    })
                });

                models.insert(
                    mid.clone(),
                    build_cloud_model_info(CloudModelBuildParams {
                        provider_id: pid,
                        model_id: mid,
                        name: &mname,
                        provider_base_url: &effective_base,
                        explicit_protocol,
                        explicit_base_url,
                        explicit_context,
                        explicit_output,
                        explicit_variants,
                        explicit_cost,
                        protocol_overrides,
                        modality_overrides,
                    }),
                );
            }
        } else if let Some(existing_p) = state.providers.get(pid) {
            models = existing_p.models.clone();
        }

        let display_name = cfg
            .get("name")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| state.providers.get(pid).map(|p| p.name.clone()))
            .unwrap_or_else(|| pid.clone());

        state.cloud_endpoints.insert(
            pid.clone(),
            CloudEndpointConfig {
                provider_id: pid.clone(),
                base_url: effective_base.clone(),
                api_key: effective_key,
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

/// Derives a friendly display name from an API base URL host.
#[must_use]
pub fn derive_provider_name(base_url: &str) -> String {
    let Ok(parsed) = url::Url::parse(base_url) else {
        return "Custom API".to_owned();
    };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if host == "api.openai.com" {
        return "OpenAI".to_owned();
    }
    if host == "api.anthropic.com" {
        return "Anthropic".to_owned();
    }
    if host == "generativelanguage.googleapis.com" {
        return "Google Gemini".to_owned();
    }
    if host == "api.deepseek.com" || host.ends_with(".deepseek.com") {
        return "DeepSeek".to_owned();
    }
    if host == "api.moonshot.cn" || host == "api.moonshot.ai" {
        return "Kimi (Moonshot)".to_owned();
    }
    if host == "open.bigmodel.cn" || host == "api.z.ai" {
        return "智谱 GLM".to_owned();
    }
    if host.contains("dashscope") && host.ends_with("aliyuncs.com") {
        return "阿里云百炼 (Qwen)".to_owned();
    }
    if matches!(
        host.as_str(),
        "api.minimaxi.com" | "api.minimax.io" | "api.minimax.chat"
    ) {
        return "MiniMax".to_owned();
    }
    if host == "openrouter.ai" {
        return "OpenRouter".to_owned();
    }
    if host.ends_with("siliconflow.cn") || host.ends_with("siliconflow.com") {
        return "硅基流动".to_owned();
    }
    if host.ends_with("volces.com") {
        return "火山方舟".to_owned();
    }
    if host == "api.x.ai" {
        return "xAI".to_owned();
    }
    if host == "api.mistral.ai" {
        return "Mistral".to_owned();
    }
    if host == "api.groq.com" {
        return "Groq".to_owned();
    }
    if host.starts_with("api.together.") {
        return "Together AI".to_owned();
    }
    let stripped = host.strip_prefix("api.").unwrap_or(&host);
    if stripped.is_empty() {
        "Custom API".to_owned()
    } else {
        stripped.to_owned()
    }
}

/// Derives a clean URL-safe provider ID slug from display name or base URL.
#[must_use]
pub fn derive_provider_id(name: &str, base_url: &str) -> String {
    let slugify = |raw: &str| -> String {
        let mut out = String::new();
        let mut prev_dash = true;
        for c in raw.chars() {
            if c.is_ascii_alphanumeric() {
                out.push(c.to_ascii_lowercase());
                prev_dash = false;
            } else if !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        }
        out.trim_matches('-').to_owned()
    };
    let from_name = slugify(name);
    if !from_name.is_empty() {
        return from_name;
    }
    if let Ok(parsed) = url::Url::parse(base_url)
        && let Some(host) = parsed.host_str()
    {
        let from_host = slugify(host);
        if !from_host.is_empty() {
            return from_host;
        }
    }
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("pigu-{ms}")
}

/// Fallback starter models when an endpoint does not implement `/models`.
#[must_use]
pub fn fallback_models_for_endpoint(base_url: &str) -> Vec<DiscoveredModel> {
    let to_models = |ids: &[&str]| -> Vec<DiscoveredModel> {
        ids.iter()
            .map(|id| DiscoveredModel {
                id: (*id).to_owned(),
                name: (*id).to_owned(),
                context: None,
                output: None,
            })
            .collect()
    };
    let Ok(parsed) = url::Url::parse(base_url) else {
        return to_models(&[
            "gpt-5.4",
            "claude-sonnet-4-6",
            "gemini-2.5-pro",
            "deepseek-chat",
        ]);
    };
    let host = parsed.host_str().unwrap_or_default().to_ascii_lowercase();
    if host == "api.anthropic.com" {
        return to_models(&["claude-sonnet-4-6", "claude-opus-4-6", "claude-haiku-4-5"]);
    }
    if host == "generativelanguage.googleapis.com" {
        return to_models(&["gemini-2.5-pro", "gemini-2.5-flash"]);
    }
    if host == "api.openai.com" {
        return to_models(&["gpt-5.4", "gpt-4.1", "gpt-4o", "o4-mini"]);
    }
    if host == "api.deepseek.com" || host.ends_with(".deepseek.com") {
        return to_models(&["deepseek-chat", "deepseek-reasoner"]);
    }
    if host == "api.moonshot.cn" || host == "api.moonshot.ai" {
        return to_models(&["kimi-k2.5", "moonshot-v1-128k"]);
    }
    if host == "open.bigmodel.cn" || host == "api.z.ai" {
        return to_models(&["glm-5", "glm-4.7", "glm-4.5-air"]);
    }
    if host.contains("dashscope") && host.ends_with("aliyuncs.com") {
        return to_models(&["qwen3-max", "qwen3-coder-plus", "qwen-plus"]);
    }
    if matches!(
        host.as_str(),
        "api.minimaxi.com" | "api.minimax.io" | "api.minimax.chat"
    ) {
        return to_models(&["MiniMax-M2.7", "MiniMax-M2.5"]);
    }
    if host == "api.x.ai" {
        return to_models(&["grok-4", "grok-3"]);
    }
    if host == "api.mistral.ai" {
        return to_models(&["mistral-large-latest", "codestral-latest"]);
    }
    if host.ends_with("volces.com") {
        return to_models(&["doubao-seed-2-0-pro-260215", "deepseek-v3-250324"]);
    }
    if host == "openrouter.ai" {
        return to_models(&[
            "anthropic/claude-sonnet-4.6",
            "openai/gpt-5.4",
            "google/gemini-2.5-pro",
            "deepseek/deepseek-chat",
        ]);
    }
    to_models(&[
        "gpt-5.4",
        "claude-sonnet-4-6",
        "gemini-2.5-pro",
        "deepseek-chat",
    ])
}

/// Fetches available models from an upstream provider's `/models` endpoint (supports `OpenAI`,
/// Anthropic, and Gemini payload schemas, auto-probing `/v1/models` and direct fallback if an
/// OS proxy fails).
pub async fn fetch_remote_models(
    client: &reqwest::Client,
    base_url: &str,
    api_key: &str,
) -> Vec<DiscoveredModel> {
    let normalized = normalize_base_url(base_url);
    if normalized.is_empty() {
        return Vec::new();
    }
    let mut candidate_urls = vec![format!("{normalized}/models")];
    let lower = normalized.to_ascii_lowercase();
    let has_version_suffix = ["/v1", "/v1beta", "/v1alpha", "/v2", "/v3", "/v4"]
        .iter()
        .any(|sfx| lower.ends_with(sfx));
    if !has_version_suffix {
        candidate_urls.push(format!("{normalized}/v1/models"));
    }

    let clean_key = api_key.trim();
    let kind = detect_endpoint_kind(Some(&normalized));
    let send_once = |http: &reqwest::Client, url: &str| {
        let mut req = http
            .get(url)
            .header("Accept", "application/json")
            .timeout(Duration::from_secs(12));
        if !clean_key.is_empty() {
            match kind {
                EndpointKind::AnthropicNative => {
                    req = req
                        .header("x-api-key", clean_key)
                        .header("anthropic-version", "2023-06-01")
                        .bearer_auth(clean_key);
                }
                EndpointKind::GeminiNative => {
                    req = req.header("x-goog-api-key", clean_key);
                }
                _ => {
                    req = req.bearer_auth(clean_key);
                }
            }
        }
        req.send()
    };

    let mut had_transport_error = false;
    for url in &candidate_urls {
        match send_once(client, url).await {
            Ok(resp) if resp.status().is_success() => {
                if let Ok(text) = resp.text().await {
                    let parsed = parse_remote_models(&text);
                    if !parsed.is_empty() {
                        return parsed;
                    }
                }
            }
            Ok(_) => {}
            Err(_) => {
                had_transport_error = true;
            }
        }
    }

    // If transport failed while an OS system proxy was active (e.g. stale proxy config), retry direct.
    if had_transport_error && detect_system_http_proxy().is_some() {
        let direct = build_direct_llm_client();
        for url in &candidate_urls {
            if let Ok(resp) = send_once(&direct, url).await
                && resp.status().is_success()
                && let Ok(text) = resp.text().await
            {
                let parsed = parse_remote_models(&text);
                if !parsed.is_empty() {
                    return parsed;
                }
            }
        }
    }

    Vec::new()
}

fn parse_remote_models(text: &str) -> Vec<DiscoveredModel> {
    let Ok(parsed) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let list = parsed
        .get("data")
        .and_then(Value::as_array)
        .or_else(|| parsed.get("models").and_then(Value::as_array))
        .or_else(|| parsed.as_array());
    let Some(items) = list else {
        return Vec::new();
    };

    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for item in items {
        let raw_id = item
            .get("id")
            .and_then(Value::as_str)
            .or_else(|| {
                item.get("name")
                    .and_then(Value::as_str)
                    .map(|n| n.strip_prefix("models/").unwrap_or(n))
            })
            .map(str::trim)
            .unwrap_or_default();
        if raw_id.is_empty() || is_non_chat_utility_model(raw_id) || !seen.insert(raw_id.to_owned())
        {
            continue;
        }
        if let Some(methods) = item
            .get("supportedGenerationMethods")
            .and_then(Value::as_array)
            && !methods.is_empty()
            && detect_model_modality(raw_id) == ProviderModality::Text
            && !methods
                .iter()
                .any(|m| m.as_str() == Some("generateContent"))
        {
            continue;
        }
        let name = item
            .get("display_name")
            .or_else(|| item.get("displayName"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                item.get("name")
                    .and_then(Value::as_str)
                    .map(|n| n.strip_prefix("models/").unwrap_or(n).trim())
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(raw_id)
            .to_owned();
        let context = item
            .get("context_length")
            .or_else(|| item.get("max_model_len"))
            .or_else(|| item.get("inputTokenLimit"))
            .and_then(Value::as_u64)
            .filter(|&v| v > 0);
        let output = item
            .get("max_output_tokens")
            .or_else(|| item.get("outputTokenLimit"))
            .and_then(Value::as_u64)
            .filter(|&v| v > 0);
        out.push(DiscoveredModel {
            id: raw_id.to_owned(),
            name,
            context,
            output,
        });
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

fn build_local_cli_model_info(id: String, name: String, variants: Vec<String>) -> ModelInfo {
    ModelInfo {
        id,
        provider_id: "local".to_owned(),
        name,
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
        variants,
        status: "active".to_owned(),
        base_url: None,
        modality: Some(ProviderModality::Text),
    }
}

fn resolve_codex_root(home_dir: &Path) -> PathBuf {
    let local = home_dir.join(".codex");
    if local.exists() {
        return local;
    }
    std::env::var_os("CODEX_HOME")
        .filter(|v| !v.is_empty())
        .map_or(local, PathBuf::from)
}

fn resolve_claude_root(home_dir: &Path) -> PathBuf {
    let local = home_dir.join(".claude");
    if local.exists() {
        return local;
    }
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map_or(local, PathBuf::from)
}

fn read_json_value(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    let cleaned = strip_jsonc(&raw);
    serde_json::from_str::<Value>(&cleaned).ok()
}

fn url_origin(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw.trim()).ok()?;
    let host = parsed.host_str()?;
    let scheme = parsed.scheme();
    let port = parsed.port().map_or_else(String::new, |p| format!(":{p}"));
    Some(format!("{scheme}://{host}{port}").to_ascii_lowercase())
}

#[derive(Default)]
struct ParsedCodexConfig {
    top_model: Option<String>,
    active_profile_model: Option<String>,
    active_provider_name: Option<String>,
    active_provider_base_url: Option<String>,
    active_provider_env_key: Option<String>,
    profile_models: Vec<String>,
    nux_models: Vec<String>,
}

fn parse_codex_config_toml(codex_root: &Path) -> ParsedCodexConfig {
    let Ok(raw) = std::fs::read_to_string(codex_root.join("config.toml")) else {
        return ParsedCodexConfig::default();
    };
    let mut parsed = ParsedCodexConfig::default();
    let mut active_profile: Option<String> = None;
    let mut profile_map: BTreeMap<String, String> = BTreeMap::new();
    let mut provider_base_urls: BTreeMap<String, String> = BTreeMap::new();
    let mut provider_env_keys: BTreeMap<String, String> = BTreeMap::new();
    let mut current_section: Option<String> = None;

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(sec) = trimmed.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            current_section = Some(sec.trim().to_owned());
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        // Strip inline TOML comments outside quotes.
        let val_raw = v.trim();
        let val = if let Some(rest) = val_raw.strip_prefix('"') {
            rest.split('"').next().unwrap_or_default().trim()
        } else if let Some(rest) = val_raw.strip_prefix('\'') {
            rest.split('\'').next().unwrap_or_default().trim()
        } else {
            val_raw.split('#').next().unwrap_or_default().trim()
        };

        match current_section.as_deref() {
            None => match key {
                "model" if !val.is_empty() => parsed.top_model = Some(val.to_owned()),
                "profile" if !val.is_empty() => active_profile = Some(val.to_owned()),
                "model_provider" if !val.is_empty() => {
                    parsed.active_provider_name = Some(val.to_owned());
                }
                _ => {}
            },
            Some("tui.model_availability_nux") => {
                let slug = key.trim_matches(['"', '\'']).trim();
                if !slug.is_empty() {
                    parsed.nux_models.push(slug.to_owned());
                }
            }
            Some("notice.model_migrations") => {
                if !val.is_empty() {
                    parsed.nux_models.push(val.to_owned());
                }
            }
            Some(sec) => {
                if let Some(prof) = sec.strip_prefix("profiles.") {
                    let pname = prof.trim().trim_matches(['"', '\'']).to_owned();
                    if key == "model" && !pname.is_empty() && !val.is_empty() {
                        profile_map.insert(pname, val.to_owned());
                    }
                } else if let Some(prov) = sec.strip_prefix("model_providers.") {
                    let pname = prov.trim().trim_matches(['"', '\'']).to_owned();
                    if !pname.is_empty() && !val.is_empty() {
                        if key == "base_url" {
                            provider_base_urls.insert(pname, val.to_owned());
                        } else if key == "env_key" {
                            provider_env_keys.insert(pname, val.to_owned());
                        }
                    }
                }
            }
        }
    }

    parsed.active_profile_model = active_profile
        .as_deref()
        .and_then(|p| profile_map.get(p).cloned());
    parsed.active_provider_base_url = parsed
        .active_provider_name
        .as_deref()
        .and_then(|p| provider_base_urls.get(p).cloned());
    parsed.active_provider_env_key = parsed
        .active_provider_name
        .as_deref()
        .and_then(|p| provider_env_keys.get(p).cloned());
    parsed.profile_models = profile_map.into_values().collect();
    parsed
}

fn read_codex_auth_api_key(codex_root: &Path) -> Option<String> {
    let doc = read_json_value(&codex_root.join("auth.json"))?;
    doc.get("OPENAI_API_KEY")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
}

fn read_dotenv_key(path: &Path, keys: &[&str]) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let body = trimmed.strip_prefix("export ").unwrap_or(trimmed).trim();
        let Some((k, v)) = body.split_once('=') else {
            continue;
        };
        let key = k.trim();
        if keys.contains(&key) {
            let val = v.trim().trim_matches(['"', '\'']).trim();
            if !val.is_empty() {
                return Some(val.to_owned());
            }
        }
    }
    None
}

/// Seeds canonical cloud providers from existing CLI/cc-switch API-key config files (read-only)
/// when the user has not already configured those providers directly in Pigu.
fn seed_cli_external_api_keys(
    state: &mut RegistryState,
    home_dir: &Path,
    protocol_overrides: &BTreeMap<String, ProviderProtocol>,
    modality_overrides: &BTreeMap<String, ProviderModality>,
) {
    // 1. Codex `~/.codex/auth.json` (`OPENAI_API_KEY`) + optional custom `base_url` from `config.toml`.
    if !state.cloud_endpoints.contains_key("openai") {
        let codex_root = resolve_codex_root(home_dir);
        let parsed_codex = parse_codex_config_toml(&codex_root);
        let codex_key = parsed_codex
            .active_provider_env_key
            .as_deref()
            .and_then(|ek| std::env::var(ek).ok())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| read_codex_auth_api_key(&codex_root));
        if let Some(key) = codex_key {
            let custom_url = parsed_codex.active_provider_base_url.as_deref();
            // Avoid duplicating an existing Pigu provider that already points at the same relay origin.
            let same_origin_exists = custom_url.and_then(url_origin).is_some_and(|orig| {
                state
                    .cloud_endpoints
                    .values()
                    .any(|ep| url_origin(&ep.base_url).as_deref() == Some(orig.as_str()))
            });
            if !same_origin_exists
                && let Some(spec) = CANONICAL_CLOUD_SPECS.iter().find(|s| s.id == "openai")
            {
                insert_canonical_provider(
                    state,
                    spec,
                    key,
                    custom_url,
                    protocol_overrides,
                    modality_overrides,
                );
            }
        }
    }

    // 2. Claude Code `~/.claude/settings*.json` (`env.ANTHROPIC_API_KEY` / `env.ANTHROPIC_AUTH_TOKEN`).
    if !state.cloud_endpoints.contains_key("anthropic") {
        let claude_root = resolve_claude_root(home_dir);
        let local_doc = read_json_value(&claude_root.join("settings.local.json"));
        let main_doc = read_json_value(&claude_root.join("settings.json"));
        let env_str = |key: &str| -> Option<String> {
            local_doc
                .as_ref()
                .and_then(|d| d.get("env"))
                .and_then(|e| e.get(key))
                .and_then(Value::as_str)
                .or_else(|| {
                    main_doc
                        .as_ref()
                        .and_then(|d| d.get("env"))
                        .and_then(|e| e.get(key))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        };
        if let Some(key) = env_str("ANTHROPIC_API_KEY").or_else(|| env_str("ANTHROPIC_AUTH_TOKEN"))
        {
            let custom_url = env_str("ANTHROPIC_BASE_URL");
            let same_origin_exists =
                custom_url
                    .as_deref()
                    .and_then(url_origin)
                    .is_some_and(|orig| {
                        state
                            .cloud_endpoints
                            .values()
                            .any(|ep| url_origin(&ep.base_url).as_deref() == Some(orig.as_str()))
                    });
            if !same_origin_exists
                && let Some(spec) = CANONICAL_CLOUD_SPECS.iter().find(|s| s.id == "anthropic")
            {
                insert_canonical_provider(
                    state,
                    spec,
                    key,
                    custom_url.as_deref(),
                    protocol_overrides,
                    modality_overrides,
                );
            }
        }
    }

    // 3. Gemini CLI `~/.gemini/.env` (`GEMINI_API_KEY` / `GOOGLE_API_KEY`).
    if !state.cloud_endpoints.contains_key("google")
        && let Some(key) = read_dotenv_key(
            &home_dir.join(".gemini").join(".env"),
            &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
        )
        && let Some(spec) = CANONICAL_CLOUD_SPECS.iter().find(|s| s.id == "google")
    {
        insert_canonical_provider(
            state,
            spec,
            key,
            None,
            protocol_overrides,
            modality_overrides,
        );
    }
}

fn infer_local_submodel_variants(model_id: &str) -> Vec<String> {
    let inferred = infer_model_reasoning_efforts(model_id);
    if inferred.is_empty() {
        vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()]
    } else {
        inferred
    }
}

fn discover_codex_sqlite_models(codex_root: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(codex_root) else {
        return Vec::new();
    };
    let mut candidates: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let rest = name
                .strip_prefix("state_")
                .and_then(|s| s.strip_suffix(".sqlite"))?;
            let num = rest.parse::<u64>().ok()?;
            Some((num, e.path()))
        })
        .collect();
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    let Some((_, db_path)) = candidates.first() else {
        return Vec::new();
    };
    let Ok(meta) = std::fs::metadata(db_path) else {
        return Vec::new();
    };
    if meta.len() == 0 {
        return Vec::new();
    }

    let query_db = |path: &Path| -> Option<Vec<String>> {
        let conn = rusqlite::Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .ok()?;
        let _ = conn.busy_timeout(Duration::from_millis(250));
        let has_threads: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'threads')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);
        if !has_threads {
            return Some(Vec::new());
        }
        let mut stmt = conn
            .prepare(
                "SELECT model FROM threads WHERE model IS NOT NULL AND trim(model) != '' ORDER BY updated_at DESC LIMIT 80",
            )
            .ok()?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0)).ok()?;
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for model in rows.flatten() {
            let clean = model.trim().to_owned();
            if !clean.is_empty() && seen.insert(clean.clone()) {
                out.push(clean);
            }
        }
        Some(out)
    };

    if let Some(direct) = query_db(db_path) {
        return direct;
    }

    // Fallback: copy SQLite + WAL/SHM sidecars into a temp dir if Codex holds an exclusive lock.
    let Some(file_name) = db_path.file_name() else {
        return Vec::new();
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_dir =
        std::env::temp_dir().join(format!("pigu-codex-sqlite-{}-{nanos}", std::process::id()));
    if std::fs::create_dir_all(&tmp_dir).is_err() {
        return Vec::new();
    }
    let tmp_db = tmp_dir.join(file_name);
    let result = if std::fs::copy(db_path, &tmp_db).is_ok() {
        for suffix in ["-wal", "-shm"] {
            let sidecar = PathBuf::from(format!("{}{suffix}", db_path.display()));
            if sidecar.is_file() {
                let dst = PathBuf::from(format!("{}{suffix}", tmp_db.display()));
                let _ = std::fs::copy(sidecar, dst);
            }
        }
        query_db(&tmp_db).unwrap_or_default()
    } else {
        Vec::new()
    };
    let _ = std::fs::remove_dir_all(&tmp_dir);
    result
}

fn discover_codex_recent_rollout_models(codex_root: &Path) -> Vec<String> {
    let sessions_root = codex_root.join("sessions");
    if !sessions_root.is_dir() {
        return Vec::new();
    }
    let list_dirs_desc = |dir: &Path, limit: usize| -> Vec<PathBuf> {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return Vec::new();
        };
        let mut items: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir())
            .collect();
        items.sort();
        items.reverse();
        items.truncate(limit);
        items
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for year in list_dirs_desc(&sessions_root, 2) {
        for month in list_dirs_desc(&year, 3) {
            for day in list_dirs_desc(&month, 4) {
                if let Ok(rd) = std::fs::read_dir(&day) {
                    for entry in rd.flatten() {
                        let path = entry.path();
                        if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                            && let Ok(meta) = entry.metadata()
                            && meta.len() > 0
                            && meta.len() <= 4 * 1024 * 1024
                        {
                            let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                            files.push((mtime, path));
                        }
                    }
                }
            }
        }
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    files.truncate(8);

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (_, path) in files {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in raw.lines().take(40) {
            if !line.contains("\"model\"") {
                continue;
            }
            let Ok(doc) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let candidate = doc
                .pointer("/payload/model")
                .or_else(|| doc.pointer("/payload/collaboration_mode/settings/model"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            if let Some(m) = candidate {
                if seen.insert(m.to_owned()) {
                    out.push(m.to_owned());
                }
                break;
            }
        }
    }
    out
}

fn normalize_claude_model_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() > 9
        && let Some((head, tail)) = trimmed.rsplit_once('-')
        && tail.len() == 8
        && tail.bytes().all(|b| b.is_ascii_digit())
    {
        return head.to_owned();
    }
    trimmed.to_owned()
}

fn is_valid_discovered_model_id(raw: &str) -> bool {
    let trimmed = raw.trim();
    !trimmed.is_empty()
        && trimmed != "<synthetic>"
        && !trimmed.starts_with('<')
        && trimmed.len() <= 120
}

fn discover_claude_recent_session_models(claude_root: &Path) -> Vec<String> {
    let projects_root = claude_root.join("projects");
    let Ok(project_entries) = std::fs::read_dir(&projects_root) else {
        return Vec::new();
    };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in project_entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for f in rd.flatten() {
                let name = f.file_name().to_string_lossy().into_owned();
                if Path::new(&name)
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
                    && !name.starts_with("agent-")
                    && let Ok(meta) = f.metadata()
                    && meta.len() > 0
                    && meta.len() <= 4 * 1024 * 1024
                {
                    let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
                    files.push((mtime, f.path()));
                }
            }
        }
    }
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    files.truncate(10);

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (_, path) in files {
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in raw.lines().rev() {
            if !line.contains("\"model\"") {
                continue;
            }
            let Ok(doc) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if let Some(raw_m) = doc.pointer("/message/model").and_then(Value::as_str) {
                let norm = normalize_claude_model_id(raw_m);
                if is_valid_discovered_model_id(&norm) {
                    if seen.insert(norm.clone()) {
                        out.push(norm);
                    }
                    break;
                }
            }
        }
    }
    out
}

fn discover_dsh_patch_models(home_dir: &Path) -> Vec<String> {
    let dsh_root = std::env::var_os("DSH_HOME")
        .filter(|v| !v.is_empty())
        .map_or_else(|| home_dir.join(".deepseek-harness"), PathBuf::from);
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for profile in ["desktop", "headless"] {
        let path = dsh_root
            .join("profiles")
            .join(profile)
            .join("cordis.patch.yml");
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut models_indent: Option<usize> = None;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let indent = line.len().saturating_sub(line.trim_start().len());
            if let Some(mi) = models_indent
                && indent <= mi
            {
                models_indent = None;
            }
            if trimmed == "models:" {
                models_indent = Some(indent);
                continue;
            }
            if models_indent.is_some()
                && let Some(rest) = trimmed
                    .strip_prefix("- id:")
                    .or_else(|| trimmed.strip_prefix("id:"))
            {
                let val = rest.trim().trim_matches(['"', '\'']).trim();
                if !val.is_empty() && !is_non_chat_utility_model(val) && seen.insert(val.to_owned())
                {
                    out.push(val.to_owned());
                }
                continue;
            }
            if let Some(rest) = trimmed.strip_prefix("model:") {
                let val = rest.trim().trim_matches(['"', '\'']).trim();
                if !val.is_empty() && !is_non_chat_utility_model(val) && seen.insert(val.to_owned())
                {
                    out.push(val.to_owned());
                }
            }
        }
    }
    out
}

fn discover_opencode_file_models(home_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let candidates = [
        home_dir
            .join(".config")
            .join("opencode")
            .join("opencode.json"),
        home_dir
            .join(".config")
            .join("opencode")
            .join("opencode.jsonc"),
    ];
    for path in candidates {
        let Some(doc) = read_json_value(&path) else {
            continue;
        };
        if let Some(default_m) = doc.get("model").and_then(Value::as_str).map(str::trim)
            && !default_m.is_empty()
            && !is_non_chat_utility_model(default_m)
            && seen.insert(default_m.to_owned())
        {
            out.push(default_m.to_owned());
        }
        for section in ["provider", "providers"] {
            if let Some(provs) = doc.get(section).and_then(Value::as_object) {
                for (pid, pval) in provs {
                    if let Some(models) = pval.get("models").and_then(Value::as_object) {
                        for mid in models.keys() {
                            if !is_non_chat_utility_model(mid) {
                                let full = format!("{pid}/{mid}");
                                if seen.insert(full.clone()) {
                                    out.push(full);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    out
}

fn read_pigu_cli_models_cache(path: &Path) -> Vec<(String, Vec<String>)> {
    let Some(doc) = read_json_value(path) else {
        return Vec::new();
    };
    let Some(arr) = doc.get("models").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr {
        let Some(mid) = item
            .as_str()
            .or_else(|| item.get("id").and_then(Value::as_str))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let efforts: Vec<String> = item
            .get("efforts")
            .and_then(Value::as_array)
            .map(|e| {
                e.iter()
                    .filter_map(Value::as_str)
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .filter(|v: &Vec<String>| !v.is_empty())
            .unwrap_or_else(|| infer_local_submodel_variants(mid));
        out.push((mid.to_owned(), efforts));
    }
    out
}

fn discover_local_cli_submodels(
    home_dir: &Path,
    engine: ExternalSourceApp,
    cloud_providers: &BTreeMap<String, ProviderInfo>,
) -> Vec<(String, String, Vec<String>)> {
    let mut out: Vec<(String, String, Vec<String>)> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut push = |id: String, name: String, variants: Vec<String>| {
        let trimmed = id.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push((trimmed.to_owned(), name, variants));
        }
    };

    match engine {
        ExternalSourceApp::Agy => {
            let mut found_cached = false;
            for cache_path in [
                home_dir
                    .join(".gemini")
                    .join("antigravity")
                    .join("pigu-models-cache.json"),
                home_dir
                    .join(".gemini")
                    .join("antigravity-cli")
                    .join("pigu-models-cache.json"),
            ] {
                for (mid, efforts) in read_pigu_cli_models_cache(&cache_path) {
                    push(mid.clone(), mid, efforts);
                    found_cached = true;
                }
            }
            if !found_cached {
                for (mid, efforts) in [
                    ("gemini-4-neon", vec!["low", "medium", "high", "xhigh"]),
                    ("gemini-4-carbon", vec!["low", "medium", "high"]),
                    ("gemini-3-pro", vec!["low", "medium", "high"]),
                    ("gemini-3-flash", vec!["low", "medium", "high"]),
                ] {
                    push(
                        mid.to_owned(),
                        mid.to_owned(),
                        efforts.into_iter().map(ToOwned::to_owned).collect(),
                    );
                }
            }
        }
        ExternalSourceApp::Codex => {
            let codex_root = resolve_codex_root(home_dir);
            let cfg = parse_codex_config_toml(&codex_root);
            if let Some(m) = &cfg.top_model {
                push(m.clone(), m.clone(), infer_local_submodel_variants(m));
            }
            if let Some(m) = &cfg.active_profile_model {
                push(m.clone(), m.clone(), infer_local_submodel_variants(m));
            }

            // Match models from any Pigu cloud provider sharing the active Codex relay origin or ID.
            let is_codex_compat = |mid: &str| -> bool {
                let lower = mid.to_ascii_lowercase();
                ((lower.starts_with("gpt-") && !lower.starts_with("gpt-image"))
                    || lower.starts_with("chatgpt-")
                    || lower.starts_with("codex")
                    || lower.starts_with("o1")
                    || lower.starts_with("o3")
                    || lower.starts_with("o4"))
                    && !is_non_chat_utility_model(mid)
            };
            let active_origin = cfg.active_provider_base_url.as_deref().and_then(url_origin);
            for (pid, cloud) in cloud_providers {
                let id_match = cfg.active_provider_name.as_deref() == Some(pid.as_str());
                let origin_match = active_origin.as_deref().is_some_and(|orig| {
                    cloud.base_url.as_deref().and_then(url_origin).as_deref() == Some(orig)
                });
                if id_match || origin_match {
                    for m in cloud.models.values() {
                        if is_codex_compat(&m.id) {
                            let variants = if m.variants.is_empty() {
                                infer_local_submodel_variants(&m.id)
                            } else {
                                m.variants.clone()
                            };
                            push(m.id.clone(), m.name.clone(), variants);
                        }
                    }
                }
            }

            for (mid, efforts) in
                read_pigu_cli_models_cache(&codex_root.join("pigu-models-cache.json"))
            {
                if is_codex_compat(&mid) {
                    push(mid.clone(), mid, efforts);
                }
            }

            // Models recorded in Codex SQLite state or recent rollout JSONLs.
            let sqlite_models = discover_codex_sqlite_models(&codex_root);
            let history_models = if sqlite_models.is_empty() {
                discover_codex_recent_rollout_models(&codex_root)
            } else {
                sqlite_models
            };
            for m in history_models {
                push(m.clone(), m.clone(), infer_local_submodel_variants(&m));
            }

            for m in cfg.profile_models.into_iter().chain(cfg.nux_models) {
                push(m.clone(), m.clone(), infer_local_submodel_variants(&m));
            }

            // Read official Codex CLI / ChatGPT subscription model cache (including real reasoning levels).
            if let Some(doc) = read_json_value(&codex_root.join("models_cache.json"))
                && let Some(models) = doc.get("models").and_then(Value::as_array)
            {
                for item in models.iter().take(25) {
                    if let Some(slug) = item
                        .get("slug")
                        .or_else(|| item.get("id"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        let efforts: Vec<String> = item
                            .get("supported_reasoning_levels")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|lvl| {
                                        lvl.as_str()
                                            .or_else(|| lvl.get("effort").and_then(Value::as_str))
                                            .map(ToOwned::to_owned)
                                    })
                                    .collect()
                            })
                            .filter(|v: &Vec<String>| !v.is_empty())
                            .unwrap_or_else(|| infer_local_submodel_variants(slug));
                        push(slug.to_owned(), slug.to_owned(), efforts);
                    }
                }
            }

            // Read Codex Desktop App / ChatGPT persisted state (`.codex-global-state.json`).
            if let Some(gs) = read_json_value(&codex_root.join(".codex-global-state.json"))
                && let Some(atoms) = gs
                    .get("electron-persisted-atom-state")
                    .and_then(Value::as_object)
            {
                for key in ["selected-model", "model"] {
                    if let Some(m) = atoms
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        push(m.to_owned(), m.to_owned(), infer_local_submodel_variants(m));
                    }
                }
                if let Some(upgrades) = atoms
                    .get("seen-model-upgrade-list")
                    .and_then(Value::as_array)
                {
                    for item in upgrades {
                        if let Some(m) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            push(m.to_owned(), m.to_owned(), infer_local_submodel_variants(m));
                        }
                    }
                }
            }

            for builtin in ["gpt-5.4", "gpt-5.3-codex", "o3", "o4-mini"] {
                push(
                    builtin.to_owned(),
                    builtin.to_owned(),
                    infer_local_submodel_variants(builtin),
                );
            }
        }
        ExternalSourceApp::Claude => {
            let claude_root = resolve_claude_root(home_dir);
            let local_settings = read_json_value(&claude_root.join("settings.local.json"));
            let settings = read_json_value(&claude_root.join("settings.json"));
            let mut raw_base_url: Option<String> = None;

            for doc in [local_settings.as_ref(), settings.as_ref()]
                .into_iter()
                .flatten()
            {
                if let Some(m) = doc.get("model").and_then(Value::as_str)
                    && is_valid_discovered_model_id(m)
                {
                    let norm = normalize_claude_model_id(m);
                    push(
                        norm.clone(),
                        norm.clone(),
                        infer_local_submodel_variants(&norm),
                    );
                }
                if let Some(env_obj) = doc.get("env").and_then(Value::as_object) {
                    if raw_base_url.is_none() {
                        raw_base_url = env_obj
                            .get("ANTHROPIC_BASE_URL")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned);
                    }
                    for key in [
                        "ANTHROPIC_MODEL",
                        "ANTHROPIC_DEFAULT_SONNET_MODEL",
                        "ANTHROPIC_DEFAULT_OPUS_MODEL",
                        "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                        "ANTHROPIC_SMALL_FAST_MODEL",
                    ] {
                        if let Some(m) = env_obj.get(key).and_then(Value::as_str)
                            && is_valid_discovered_model_id(m)
                        {
                            let norm = normalize_claude_model_id(m);
                            push(
                                norm.clone(),
                                norm.clone(),
                                infer_local_submodel_variants(&norm),
                            );
                        }
                    }
                }
            }

            if let Some(orig) = raw_base_url.as_deref().and_then(url_origin) {
                for cloud in cloud_providers.values() {
                    if cloud.base_url.as_deref().and_then(url_origin).as_deref()
                        == Some(orig.as_str())
                    {
                        for m in cloud.models.values() {
                            if m.id.starts_with("claude-") && is_valid_discovered_model_id(&m.id) {
                                let variants = if m.variants.is_empty() {
                                    infer_local_submodel_variants(&m.id)
                                } else {
                                    m.variants.clone()
                                };
                                push(m.id.clone(), m.name.clone(), variants);
                            }
                        }
                    }
                }
            }

            for (mid, efforts) in
                read_pigu_cli_models_cache(&claude_root.join("pigu-models-cache.json"))
            {
                if is_valid_discovered_model_id(&mid) {
                    push(mid.clone(), mid, efforts);
                }
            }

            for m in discover_claude_recent_session_models(&claude_root) {
                push(m.clone(), m.clone(), infer_local_submodel_variants(&m));
            }

            if let Some(claude_json) = read_json_value(&home_dir.join(".claude.json"))
                && let Some(projs) = claude_json.get("projects").and_then(Value::as_object)
            {
                for proj in projs.values() {
                    if let Some(usage) = proj.get("lastModelUsage").and_then(Value::as_object) {
                        for raw_m in usage.keys() {
                            if is_valid_discovered_model_id(raw_m) {
                                let norm = normalize_claude_model_id(raw_m);
                                push(
                                    norm.clone(),
                                    norm.clone(),
                                    infer_local_submodel_variants(&norm),
                                );
                            }
                        }
                    }
                }
            }

            if let Some(stats) = read_json_value(&claude_root.join("stats-cache.json"))
                && let Some(usage) = stats.get("modelUsage").and_then(Value::as_object)
            {
                for raw_m in usage.keys() {
                    if is_valid_discovered_model_id(raw_m) {
                        let norm = normalize_claude_model_id(raw_m);
                        push(
                            norm.clone(),
                            norm.clone(),
                            infer_local_submodel_variants(&norm),
                        );
                    }
                }
            }

            for builtin in ["claude-sonnet-4-6", "claude-opus-4-6", "claude-haiku-4-5"] {
                push(
                    builtin.to_owned(),
                    builtin.to_owned(),
                    infer_local_submodel_variants(builtin),
                );
            }
        }
        ExternalSourceApp::OpenCode => {
            let mut added = false;
            for full in discover_opencode_file_models(home_dir) {
                let tail = full.rsplit('/').next().unwrap_or(&full);
                push(
                    full.clone(),
                    full.clone(),
                    infer_local_submodel_variants(tail),
                );
                added = true;
            }
            for p in cloud_providers.values() {
                for m in p.models.values() {
                    let full = format!("{}/{}", p.id, m.id);
                    let variants = if m.variants.is_empty() {
                        infer_local_submodel_variants(&m.id)
                    } else {
                        m.variants.clone()
                    };
                    push(full, m.name.clone(), variants);
                    added = true;
                }
            }
            if !added {
                for builtin in [
                    "claude-sonnet-4-6",
                    "claude-opus-4-6",
                    "gpt-5.4",
                    "gemini-2.5-pro",
                ] {
                    push(
                        builtin.to_owned(),
                        builtin.to_owned(),
                        infer_local_submodel_variants(builtin),
                    );
                }
            }
        }
        ExternalSourceApp::DeepSeekHarness => {
            for m in discover_dsh_patch_models(home_dir) {
                push(m.clone(), m.clone(), infer_local_submodel_variants(&m));
            }
            for builtin in ["deepseek-flash", "deepseek-reasoner", "deepseek-chat"] {
                push(
                    builtin.to_owned(),
                    builtin.to_owned(),
                    infer_local_submodel_variants(builtin),
                );
            }
            for full in discover_opencode_file_models(home_dir) {
                let bare = full.split_once('/').map_or(full.as_str(), |(_, m)| m);
                push(
                    bare.to_owned(),
                    bare.to_owned(),
                    infer_local_submodel_variants(bare),
                );
            }
            for p in cloud_providers.values() {
                for m in p.models.values() {
                    let variants = if m.variants.is_empty() {
                        infer_local_submodel_variants(&m.id)
                    } else {
                        m.variants.clone()
                    };
                    push(m.id.clone(), m.name.clone(), variants);
                }
            }
        }
        ExternalSourceApp::Pi => {
            let pi_dir = home_dir.join(".pi").join("agent");
            if let Some(settings) = read_json_value(&pi_dir.join("settings.json")) {
                if let Some(m) = settings
                    .get("defaultModel")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    push(m.to_owned(), m.to_owned(), infer_local_submodel_variants(m));
                }
                if let Some(enabled) = settings.get("enabledModels").and_then(Value::as_array) {
                    for item in enabled {
                        if let Some(m) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            push(m.to_owned(), m.to_owned(), infer_local_submodel_variants(m));
                        }
                    }
                }
            }
            if let Some(models_doc) = read_json_value(&pi_dir.join("models.json"))
                && let Some(provs) = models_doc.get("providers").and_then(Value::as_object)
            {
                for pval in provs.values() {
                    if let Some(arr) = pval.get("models").and_then(Value::as_array) {
                        for item in arr {
                            if let Some(m) = item
                                .as_str()
                                .or_else(|| item.get("id").and_then(Value::as_str))
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                push(m.to_owned(), m.to_owned(), infer_local_submodel_variants(m));
                            }
                        }
                    }
                }
            }
            for builtin in [
                "claude-sonnet-4-6",
                "claude-opus-4-6",
                "gpt-5.4",
                "gemini-2.5-pro",
            ] {
                push(
                    builtin.to_owned(),
                    builtin.to_owned(),
                    infer_local_submodel_variants(builtin),
                );
            }
        }
        ExternalSourceApp::Cursor => {
            if let Some(doc) = read_json_value(&home_dir.join(".cursor").join("cli-config.json")) {
                for key in ["model", "defaultModel"] {
                    if let Some(m) = doc
                        .get(key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        push(m.to_owned(), m.to_owned(), infer_local_submodel_variants(m));
                    }
                }
            }
            for builtin in [
                "claude-sonnet-4-6",
                "claude-opus-4-6",
                "gpt-5.4",
                "gemini-2.5-pro",
            ] {
                push(
                    builtin.to_owned(),
                    builtin.to_owned(),
                    infer_local_submodel_variants(builtin),
                );
            }
        }
        ExternalSourceApp::Grok => {
            if let Some(doc) = read_json_value(&home_dir.join(".grok").join("user-settings.json")) {
                if let Some(m) = doc
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    push(m.to_owned(), m.to_owned(), infer_local_submodel_variants(m));
                }
                if let Some(arr) = doc.get("models").and_then(Value::as_array) {
                    for item in arr {
                        if let Some(m) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            push(m.to_owned(), m.to_owned(), infer_local_submodel_variants(m));
                        }
                    }
                }
            }
            for builtin in ["grok-4.7", "grok-4", "grok-code-fast-1", "grok-3-mini"] {
                push(
                    builtin.to_owned(),
                    builtin.to_owned(),
                    infer_local_submodel_variants(builtin),
                );
            }
        }
        ExternalSourceApp::WorkBuddy => {
            for dir_name in [".workbuddy", ".codebuddy"] {
                if let Some(doc) = read_json_value(&home_dir.join(dir_name).join("settings.json"))
                    && let Some(m) = doc
                        .get("model")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                {
                    push(m.to_owned(), m.to_owned(), infer_local_submodel_variants(m));
                }
            }
            for builtin in ["claude-sonnet-4-6", "gpt-5.4", "glm-5", "kimi-k2.5"] {
                push(
                    builtin.to_owned(),
                    builtin.to_owned(),
                    infer_local_submodel_variants(builtin),
                );
            }
        }
    }

    out
}

fn resolve_native_alias_engine(
    model_ref: &ModelRef,
) -> Option<pigu_schema::session::ExternalSourceApp> {
    pigu_schema::session::ExternalSourceApp::from_model_ref(&model_ref.provider_id, &model_ref.id)
}

/// Runs `agy models` (with a 10s timeout) to refresh `~/.gemini/antigravity/pigu-models-cache.json`.
pub async fn refresh_agy_models_cache(home_dir: &Path) -> bool {
    let Some(bin) = crate::native_cli::resolve_engine_binary(ExternalSourceApp::Agy, home_dir)
    else {
        return false;
    };
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(["models"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    apply_cli_runtime_env(&mut cmd, Some(home_dir));
    #[cfg(windows)]
    {
        cmd.creation_flags(0x0800_0000);
    }
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut models = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Ok(parsed) = serde_json::from_str::<Value>(stdout.trim())
        && let Some(arr) = parsed
            .as_array()
            .or_else(|| parsed.get("models").and_then(Value::as_array))
    {
        for item in arr {
            if let Some(id) = item
                .as_str()
                .or_else(|| item.get("id").and_then(Value::as_str))
                .map(str::trim)
                .filter(|s| !s.is_empty())
                && seen.insert(id.to_owned())
            {
                let efforts: Vec<String> = item
                    .get("efforts")
                    .and_then(Value::as_array)
                    .map(|e| {
                        e.iter()
                            .filter_map(Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .filter(|v: &Vec<String>| !v.is_empty())
                    .unwrap_or_else(|| {
                        vec![
                            "low".to_owned(),
                            "medium".to_owned(),
                            "high".to_owned(),
                            "xhigh".to_owned(),
                        ]
                    });
                models.push(serde_json::json!({ "id": id, "efforts": efforts }));
            }
        }
    } else {
        for line in stdout.lines() {
            let trimmed = line.trim().trim_start_matches(['-', '*', '•', ' ']);
            let first = trimmed.split_whitespace().next().unwrap_or_default();
            if first.len() >= 3
                && first
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
                && (first.contains("gemini")
                    || first.contains("claude")
                    || first.contains("gpt")
                    || first.contains("neon")
                    || first.contains("carbon")
                    || first.contains("helium")
                    || first.contains("hydrogen"))
                && seen.insert(first.to_owned())
            {
                models.push(serde_json::json!({
                    "id": first,
                    "efforts": ["low", "medium", "high", "xhigh"]
                }));
            }
        }
    }
    if models.is_empty() {
        return false;
    }
    let cache_dir = home_dir.join(".gemini").join("antigravity");
    let _ = std::fs::create_dir_all(&cache_dir);
    let cache_path = cache_dir.join("pigu-models-cache.json");
    if let Ok(encoded) = serde_json::to_string_pretty(&serde_json::json!({ "models": models })) {
        return std::fs::write(cache_path, format!("{encoded}\n")).is_ok();
    }
    false
}

/// Probes upstream `/models` for Codex or Claude native CLIs when they are configured with
/// custom API endpoints (`~/.codex/config.toml` + `auth.json`, or `~/.claude/settings*.json`),
/// writing only Pigu's own `pigu-models-cache.json` (never modifying vendor config files).
pub async fn refresh_local_cli_api_models_cache(
    client: &reqwest::Client,
    home_dir: &Path,
    target: Option<&str>,
) -> bool {
    let mut updated = false;
    let want_codex = matches!(target, None | Some("local" | "local:codex" | "codex"));
    let want_claude = matches!(target, None | Some("local" | "local:claude" | "claude"));

    if want_codex {
        let codex_root = resolve_codex_root(home_dir);
        let cfg = parse_codex_config_toml(&codex_root);
        let api_key = cfg
            .active_provider_env_key
            .as_deref()
            .and_then(|ek| std::env::var(ek).ok())
            .filter(|s| !s.trim().is_empty())
            .or_else(|| read_codex_auth_api_key(&codex_root));
        let base_url = cfg.active_provider_base_url.or_else(|| {
            api_key
                .as_ref()
                .map(|_| "https://api.openai.com/v1".to_owned())
        });
        if let (Some(url), Some(key)) = (base_url, api_key) {
            let discovered = fetch_remote_models(client, &url, &key).await;
            let entries: Vec<Value> = discovered
                .into_iter()
                .filter(|m| {
                    let lower = m.id.to_ascii_lowercase();
                    (lower.starts_with("gpt-") && !lower.starts_with("gpt-image"))
                        || lower.starts_with("chatgpt-")
                        || lower.starts_with("codex")
                        || lower.starts_with("o1")
                        || lower.starts_with("o3")
                        || lower.starts_with("o4")
                })
                .map(|m| {
                    let efforts = infer_local_submodel_variants(&m.id);
                    serde_json::json!({ "id": m.id, "efforts": efforts })
                })
                .collect();
            if !entries.is_empty()
                && std::fs::create_dir_all(&codex_root).is_ok()
                && let Ok(encoded) =
                    serde_json::to_string_pretty(&serde_json::json!({ "models": entries }))
                && std::fs::write(
                    codex_root.join("pigu-models-cache.json"),
                    format!("{encoded}\n"),
                )
                .is_ok()
            {
                updated = true;
            }
        }
    }

    if want_claude {
        let claude_root = resolve_claude_root(home_dir);
        let local_doc = read_json_value(&claude_root.join("settings.local.json"));
        let main_doc = read_json_value(&claude_root.join("settings.json"));
        let env_str = |key: &str| -> Option<String> {
            local_doc
                .as_ref()
                .and_then(|d| d.get("env"))
                .and_then(|e| e.get(key))
                .and_then(Value::as_str)
                .or_else(|| {
                    main_doc
                        .as_ref()
                        .and_then(|d| d.get("env"))
                        .and_then(|e| e.get(key))
                        .and_then(Value::as_str)
                })
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToOwned::to_owned)
        };
        let api_key = env_str("ANTHROPIC_API_KEY").or_else(|| env_str("ANTHROPIC_AUTH_TOKEN"));
        let base_url = env_str("ANTHROPIC_BASE_URL").or_else(|| {
            api_key
                .as_ref()
                .map(|_| "https://api.anthropic.com/v1".to_owned())
        });
        if let (Some(url), Some(key)) = (base_url, api_key) {
            let discovered = fetch_remote_models(client, &url, &key).await;
            let entries: Vec<Value> = discovered
                .into_iter()
                .filter(|m| m.id.to_ascii_lowercase().contains("claude"))
                .map(|m| {
                    let norm = normalize_claude_model_id(&m.id);
                    let efforts = infer_local_submodel_variants(&norm);
                    serde_json::json!({ "id": norm, "efforts": efforts })
                })
                .collect();
            if !entries.is_empty()
                && std::fs::create_dir_all(&claude_root).is_ok()
                && let Ok(encoded) =
                    serde_json::to_string_pretty(&serde_json::json!({ "models": entries }))
                && std::fs::write(
                    claude_root.join("pigu-models-cache.json"),
                    format!("{encoded}\n"),
                )
                .is_ok()
            {
                updated = true;
            }
        }
    }

    updated
}

fn pick_default_model(providers: &BTreeMap<String, ProviderInfo>) -> Option<ModelRef> {
    const PRIORITY: &[&str] = &[
        "pigutoken",
        "anthropic",
        "openai",
        "google",
        "deepseek",
        "openrouter",
        "local",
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

    #[test]
    fn discovers_agy_codex_and_claude_submodels_from_local_caches() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        std::fs::create_dir_all(home.join(".gemini/antigravity")).unwrap();
        std::fs::write(
            home.join(".gemini/antigravity/pigu-models-cache.json"),
            r#"{"models":[{"id":"gemini-4-neon","efforts":["low","medium","high","xhigh"]},{"id":"gemini-4-carbon","efforts":["low","high"]}]}"#,
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "model_provider = \"pigutoken\"\nmodel = \"gpt-5.6-terra\"\n[tui.model_availability_nux]\n\"gpt-6-sol\" = 4\n[projects.\"/opt\"]\ntrust_level = \"trusted\"\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".codex/models_cache.json"),
            r#"{"models":[{"slug":"gpt-6.1-sol"},{"slug":"gpt-6-astra"}]}"#,
        )
        .unwrap();
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::write(
            home.join(".claude/settings.json"),
            r#"{"model":"opus[1m]"}"#,
        )
        .unwrap();

        let empty = BTreeMap::new();
        let agy = discover_local_cli_submodels(home, ExternalSourceApp::Agy, &empty);
        assert_eq!(agy.len(), 2);
        assert_eq!(agy[0].0, "gemini-4-neon");
        assert_eq!(agy[0].2, vec!["low", "medium", "high", "xhigh"]);

        let mut clouds = BTreeMap::new();
        let mut pigu_models = BTreeMap::new();
        for mid in ["gpt-6.2-sol", "gpt-image-2"] {
            pigu_models.insert(
                mid.to_owned(),
                ModelInfo {
                    id: mid.to_owned(),
                    provider_id: "pigutoken".to_owned(),
                    name: mid.to_owned(),
                    protocol: None,
                    model_type: "chat".to_owned(),
                    limit: ModelLimit {
                        context: 400_000,
                        input: None,
                        output: 32_768,
                    },
                    cost: ModelCost::default(),
                    capabilities: ModelCapabilities::default(),
                    variants: Vec::new(),
                    status: "active".to_owned(),
                    base_url: None,
                    modality: None,
                },
            );
        }
        clouds.insert(
            "pigutoken".to_owned(),
            ProviderInfo {
                id: "pigutoken".to_owned(),
                name: "PiguToken".to_owned(),
                source: "custom".to_owned(),
                env: Vec::new(),
                base_url: Some("https://pigutoken.com/v1".to_owned()),
                available: true,
                binary_path: None,
                models: pigu_models,
            },
        );
        let codex = discover_local_cli_submodels(home, ExternalSourceApp::Codex, &clouds);
        let codex_ids: Vec<&str> = codex.iter().map(|(id, _, _)| id.as_str()).collect();
        assert!(codex_ids.contains(&"gpt-5.6-terra"));
        assert!(codex_ids.contains(&"gpt-6-sol"));
        assert!(codex_ids.contains(&"gpt-6.2-sol"));
        assert!(!codex_ids.contains(&"gpt-image-2"));
        assert!(codex_ids.contains(&"gpt-6.1-sol"));
        assert!(codex_ids.contains(&"gpt-5.4"));

        let claude = discover_local_cli_submodels(home, ExternalSourceApp::Claude, &empty);
        let claude_ids: Vec<&str> = claude.iter().map(|(id, _, _)| id.as_str()).collect();
        assert!(claude_ids.contains(&"opus[1m]"));
        assert!(claude_ids.contains(&"claude-sonnet-4-6"));
    }

    #[test]
    fn discovers_cc_switch_auth_sqlite_global_state_pi_and_dsh_models() {
        let dir = TempDir::new().unwrap();
        let home = dir.path();
        let cfg_dir = home.join(".config").join("pigu");
        std::fs::create_dir_all(&cfg_dir).unwrap();

        // 1. Codex auth.json + config.toml custom relay + models_cache with efforts + global-state + SQLite
        let codex_dir = home.join(".codex");
        std::fs::create_dir_all(&codex_dir).unwrap();
        std::fs::write(
            codex_dir.join("auth.json"),
            r#"{"OPENAI_API_KEY":"sk-codex-test"}"#,
        )
        .unwrap();
        std::fs::write(
            codex_dir.join("config.toml"),
            "profile = \"work\"\nmodel_provider = \"myrelay\"\n[profiles.work]\nmodel = \"gpt-5.4-pro\"\n[model_providers.myrelay]\nbase_url = \"https://relay.example.com/v1\"\n[notice.model_migrations]\n\"gpt-5.2\" = \"gpt-5.4\"\n",
        )
        .unwrap();
        std::fs::write(
            codex_dir.join("models_cache.json"),
            r#"{"models":[{"slug":"gpt-5.4-codex","supported_reasoning_levels":[{"effort":"low"},{"effort":"medium"},{"effort":"high"},{"effort":"xhigh"}]}]}"#,
        )
        .unwrap();
        std::fs::write(
            codex_dir.join(".codex-global-state.json"),
            r#"{"electron-persisted-atom-state":{"selected-model":"gpt-6.0-preview","seen-model-upgrade-list":["gpt-5.5"]}}"#,
        )
        .unwrap();
        let conn = rusqlite::Connection::open(codex_dir.join("state_2.sqlite")).unwrap();
        conn.execute(
            "CREATE TABLE threads (id TEXT PRIMARY KEY, model TEXT, updated_at INTEGER)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO threads (id, model, updated_at) VALUES ('t1', 'o3-pro', 1000)",
            [],
        )
        .unwrap();
        drop(conn);

        // 2. Claude settings.local.json + ~/.claude.json + stats-cache.json
        let claude_dir = home.join(".claude");
        std::fs::create_dir_all(&claude_dir).unwrap();
        std::fs::write(
            claude_dir.join("settings.local.json"),
            r#"{"model":"claude-opus-4-6-20260201","env":{"ANTHROPIC_BASE_URL":"https://relay.example.com/anthropic/v1"}}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".claude.json"),
            r#"{"projects":{"/repo":{"lastModelUsage":{"claude-sonnet-4-6-20260217":{}}}}}"#,
        )
        .unwrap();

        // 3. Pi settings.json + models.json & DSH cordis.patch.yml
        let pi_dir = home.join(".pi").join("agent");
        std::fs::create_dir_all(&pi_dir).unwrap();
        std::fs::write(
            pi_dir.join("settings.json"),
            r#"{"defaultModel":"gpt-5.4","enabledModels":["claude-opus-4-6"]}"#,
        )
        .unwrap();
        std::fs::write(
            pi_dir.join("models.json"),
            r#"{"providers":{"custom":{"models":[{"id":"qwen3-coder-max"}]}}}"#,
        )
        .unwrap();
        let dsh_dir = home
            .join(".deepseek-harness")
            .join("profiles")
            .join("desktop");
        std::fs::create_dir_all(&dsh_dir).unwrap();
        std::fs::write(
            dsh_dir.join("cordis.patch.yml"),
            "model: deepseek-v4-preview\nmodels:\n  - id: deepseek-r2\n",
        )
        .unwrap();

        // Verify origin-matched cloud provider feeds both Codex and Claude.
        let mut clouds = BTreeMap::new();
        let mut relay_models = BTreeMap::new();
        for mid in ["gpt-6.3-codex", "claude-mythos-5"] {
            relay_models.insert(
                mid.to_owned(),
                ModelInfo {
                    id: mid.to_owned(),
                    provider_id: "custom-gw".to_owned(),
                    name: mid.to_owned(),
                    protocol: None,
                    model_type: "chat".to_owned(),
                    limit: ModelLimit {
                        context: 200_000,
                        input: None,
                        output: 32_000,
                    },
                    cost: ModelCost::default(),
                    capabilities: ModelCapabilities::default(),
                    variants: Vec::new(),
                    status: "active".to_owned(),
                    base_url: None,
                    modality: None,
                },
            );
        }
        clouds.insert(
            "custom-gw".to_owned(),
            ProviderInfo {
                id: "custom-gw".to_owned(),
                name: "Custom GW".to_owned(),
                source: "custom".to_owned(),
                env: Vec::new(),
                base_url: Some("https://relay.example.com/v1".to_owned()),
                available: true,
                binary_path: None,
                models: relay_models,
            },
        );

        let codex = discover_local_cli_submodels(home, ExternalSourceApp::Codex, &clouds);
        let codex_ids: Vec<&str> = codex.iter().map(|(id, _, _)| id.as_str()).collect();
        assert!(codex_ids.contains(&"gpt-5.4-pro"));
        assert!(codex_ids.contains(&"gpt-6.3-codex"));
        assert!(codex_ids.contains(&"o3-pro"));
        assert!(codex_ids.contains(&"gpt-6.0-preview"));
        assert!(codex_ids.contains(&"gpt-5.5"));
        let codex_xhigh = codex
            .iter()
            .find(|(id, _, _)| id == "gpt-5.4-codex")
            .unwrap();
        assert!(codex_xhigh.2.iter().any(|e| e == "xhigh"));

        let claude = discover_local_cli_submodels(home, ExternalSourceApp::Claude, &clouds);
        let claude_ids: Vec<&str> = claude.iter().map(|(id, _, _)| id.as_str()).collect();
        assert!(claude_ids.contains(&"claude-opus-4-6"));
        assert!(claude_ids.contains(&"claude-mythos-5"));

        let pi = discover_local_cli_submodels(home, ExternalSourceApp::Pi, &empty_map());
        assert!(pi.iter().any(|(id, _, _)| id == "qwen3-coder-max"));

        let dsh =
            discover_local_cli_submodels(home, ExternalSourceApp::DeepSeekHarness, &empty_map());
        assert!(dsh.iter().any(|(id, _, _)| id == "deepseek-v4-preview"));
        assert!(dsh.iter().any(|(id, _, _)| id == "deepseek-r2"));

        // Verify cc-switch ~/.codex/auth.json seeds `openai` cloud endpoint automatically.
        let reg = ProviderRegistry::load(home, &cfg_dir);
        let ep = reg.cloud_endpoint("openai").unwrap();
        assert_eq!(ep.api_key, "sk-codex-test");
        assert_eq!(ep.base_url, "https://relay.example.com/v1");
    }

    fn empty_map() -> BTreeMap<String, ProviderInfo> {
        BTreeMap::new()
    }
}
