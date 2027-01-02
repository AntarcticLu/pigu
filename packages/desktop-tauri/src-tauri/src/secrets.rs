//! Cross-platform OS-backed secret storage for desktop GUI plugins (`desktop.secrets`).
//!
//! Each plugin is strictly isolated to its own host-bound namespace (`plugin:<id>`). Secret values
//! are never passed via command-line arguments (preventing `ps` exposure) and are never logged.

#[cfg(not(target_os = "macos"))]
use std::path::PathBuf;
#[cfg(not(target_os = "android"))]
use std::process::Stdio;

use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
#[cfg(not(target_os = "android"))]
use tokio::io::AsyncWriteExt;
#[cfg(not(target_os = "android"))]
use tokio::process::Command;

use crate::error::{DesktopError, DesktopResult};

/// Maximum UTF-8 byte length for a single stored secret (64 KiB).
const MAX_SECRET_BYTES: usize = 64 * 1024;
/// Maximum namespace length.
const MAX_NAMESPACE_LEN: usize = 128;
/// Maximum key length.
const MAX_KEY_LEN: usize = 128;
/// macOS Keychain / Linux Secret Service prefix.
const SERVICE_PREFIX: &str = "com.pigu.desktop.secret.";

/// Native OS secret store host routed via `"desktop.secrets"`.
#[derive(Debug, Default)]
pub struct SecretsHost;

impl SecretsHost {
    /// Creates a new `SecretsHost`.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Reports the active OS secret storage backend name.
    #[must_use]
    pub const fn backend_name() -> &'static str {
        if cfg!(target_os = "macos") {
            "keychain"
        } else if cfg!(target_os = "windows") {
            "dpapi"
        } else {
            "secret-service"
        }
    }

    /// Dispatches a `"desktop.secrets"` plugin RPC call.
    pub async fn handle_call(&self, method: &str, input: Value) -> DesktopResult<Value> {
        let _ = self;
        match method {
            "backend" => Ok(json!({ "backend": Self::backend_name() })),
            "get" => {
                let namespace = required_str(&input, "namespace")?;
                let key = required_str(&input, "key")?;
                validate_namespace(&namespace)?;
                validate_key(&key)?;
                let value = get_secret(&namespace, &key).await?;
                Ok(json!({ "value": value }))
            }
            "set" => {
                let namespace = required_str(&input, "namespace")?;
                let key = required_str(&input, "key")?;
                let value = required_str(&input, "value")?;
                validate_namespace(&namespace)?;
                validate_key(&key)?;
                validate_secret_value(&value)?;
                let backend = set_secret(&namespace, &key, &value).await?;
                Ok(json!({ "stored": true, "backend": backend }))
            }
            "delete" => {
                let namespace = required_str(&input, "namespace")?;
                let key = required_str(&input, "key")?;
                validate_namespace(&namespace)?;
                validate_key(&key)?;
                let deleted = delete_secret(&namespace, &key).await?;
                Ok(json!({ "deleted": deleted }))
            }
            other => Err(DesktopError::Plugin {
                code: "unknown_method".into(),
                message: format!("unknown desktop.secrets method `{other}`"),
            }),
        }
    }
}

fn required_str(input: &Value, field: &str) -> DesktopResult<String> {
    input
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| DesktopError::InvalidArgument(format!("missing string field `{field}`")))
}

fn validate_namespace(namespace: &str) -> DesktopResult<()> {
    if namespace.is_empty()
        || namespace.len() > MAX_NAMESPACE_LEN
        || namespace.contains("..")
        || !namespace
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':'))
    {
        return Err(DesktopError::InvalidArgument(
            "invalid secret namespace: use 1-128 characters from [a-zA-Z0-9._:-]".into(),
        ));
    }
    Ok(())
}

fn validate_key(key: &str) -> DesktopResult<()> {
    if key.is_empty()
        || key.len() > MAX_KEY_LEN
        || key.contains("..")
        || !key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b':' | b'/'))
    {
        return Err(DesktopError::InvalidArgument(
            "invalid secret key: use 1-128 characters from [a-zA-Z0-9._:/-]".into(),
        ));
    }
    Ok(())
}

fn validate_secret_value(value: &str) -> DesktopResult<()> {
    if value.len() > MAX_SECRET_BYTES {
        return Err(DesktopError::InvalidArgument(format!(
            "secret exceeds maximum size of {MAX_SECRET_BYTES} bytes"
        )));
    }
    Ok(())
}

fn encode_secret_b64(value: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(value.as_bytes())
}

fn decode_secret_b64(encoded: &str) -> DesktopResult<String> {
    let trimmed = encoded.trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|err| DesktopError::Plugin {
            code: "secret_decode".into(),
            message: format!("stored secret is not valid base64: {err}"),
        })?;
    String::from_utf8(bytes).map_err(|err| DesktopError::Plugin {
        code: "secret_decode".into(),
        message: format!("stored secret is not valid UTF-8: {err}"),
    })
}

#[cfg_attr(any(target_os = "windows", target_os = "android"), allow(dead_code))]
fn service_name(namespace: &str) -> String {
    format!("{SERVICE_PREFIX}{namespace}")
}

#[cfg_attr(target_os = "macos", allow(dead_code))]
fn hashed_entry_filename(namespace: &str, key: &str, ext: &str) -> String {
    let mut ns_hash = Sha256::new();
    ns_hash.update(namespace.as_bytes());
    let ns_hex: String = hex::encode(ns_hash.finalize()).chars().take(16).collect();

    let mut key_hash = Sha256::new();
    key_hash.update(key.as_bytes());
    let key_hex: String = hex::encode(key_hash.finalize()).chars().take(32).collect();

    format!("{ns_hex}_{key_hex}.{ext}")
}

// ---- macOS Login Keychain backend (Apple-signed `/usr/bin/security -i`, stdin-only) ----

#[cfg(target_os = "macos")]
async fn set_secret(namespace: &str, key: &str, value: &str) -> DesktopResult<&'static str> {
    let service = service_name(namespace);
    let b64 = encode_secret_b64(value);
    // `service`, `key`, and `b64` are strictly validated ASCII tokens with no whitespace or quotes.
    let script = format!("add-generic-password -U -s {service} -a {key} -w {b64}\n");
    let mut child = Command::new("/usr/bin/security")
        .arg("-i")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| DesktopError::Plugin {
            code: "keychain_unavailable".into(),
            message: format!("failed to launch macOS security tool: {err}"),
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(script.as_bytes())
            .await
            .map_err(|err| DesktopError::Plugin {
                code: "keychain_write".into(),
                message: format!("failed writing secret to Keychain stdin: {err}"),
            })?;
        stdin.shutdown().await.ok();
    }

    let output = child.wait_with_output().await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(DesktopError::Plugin {
            code: "keychain_write".into(),
            message: format!("macOS Keychain refused storing secret: {}", stderr.trim()),
        });
    }
    Ok("keychain")
}

#[cfg(target_os = "macos")]
async fn get_secret(namespace: &str, key: &str) -> DesktopResult<Option<String>> {
    let service = service_name(namespace);
    let output = Command::new("/usr/bin/security")
        .args(["find-generic-password", "-s", &service, "-a", key, "-w"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|err| DesktopError::Plugin {
            code: "keychain_unavailable".into(),
            message: format!("failed to launch macOS security tool: {err}"),
        })?;

    if !output.status.success() {
        // Exit code 44 is `errSecItemNotFound`.
        if output.status.code() == Some(44) {
            return Ok(None);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("could not be found") {
            return Ok(None);
        }
        return Err(DesktopError::Plugin {
            code: "keychain_read".into(),
            message: format!("macOS Keychain read failed: {}", stderr.trim()),
        });
    }

    let raw = String::from_utf8_lossy(&output.stdout);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    Ok(Some(decode_secret_b64(trimmed)?))
}

#[cfg(target_os = "macos")]
async fn delete_secret(namespace: &str, key: &str) -> DesktopResult<bool> {
    let service = service_name(namespace);
    let output = Command::new("/usr/bin/security")
        .args(["delete-generic-password", "-s", &service, "-a", key])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .await
        .map_err(|err| DesktopError::Plugin {
            code: "keychain_unavailable".into(),
            message: format!("failed to launch macOS security tool: {err}"),
        })?;

    if output.status.success() {
        return Ok(true);
    }
    if output.status.code() == Some(44) {
        return Ok(false);
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("could not be found") {
        return Ok(false);
    }
    Err(DesktopError::Plugin {
        code: "keychain_delete".into(),
        message: format!("macOS Keychain delete failed: {}", stderr.trim()),
    })
}

// ---- Windows DPAPI backend (`CurrentUser` hardware/account encryption, stdin-only) ----

#[cfg(target_os = "windows")]
fn windows_secret_path(namespace: &str, key: &str) -> DesktopResult<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .ok_or_else(|| DesktopError::Plugin {
            code: "dpapi_path".into(),
            message: "unable to resolve Windows LOCALAPPDATA directory".into(),
        })?;
    let dir = base.join("Pigu").join("secrets");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(hashed_entry_filename(namespace, key, "dpapi")))
}

#[cfg(target_os = "windows")]
async fn run_dpapi_powershell(script: &str, stdin_payload: &str) -> DesktopResult<String> {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let mut child = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-Command",
            script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| DesktopError::Plugin {
            code: "dpapi_unavailable".into(),
            message: format!("failed to launch PowerShell DPAPI helper: {err}"),
        })?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(stdin_payload.as_bytes()).await?;
        stdin.shutdown().await.ok();
    }

    let output = child.wait_with_output().await?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(DesktopError::Plugin {
            code: "dpapi_failed".into(),
            message: format!("Windows DPAPI helper failed: {}", stderr.trim()),
        });
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(target_os = "windows")]
async fn set_secret(namespace: &str, key: &str, value: &str) -> DesktopResult<&'static str> {
    let path = windows_secret_path(namespace, key)?;
    let b64 = encode_secret_b64(value);
    let entropy = encode_secret_b64(&format!("{SERVICE_PREFIX}{namespace}:{key}"));
    let script = format!(
        "Add-Type -AssemblyName System.Security; \
         $in = [Console]::In.ReadToEnd().Trim(); \
         $plain = [Convert]::FromBase64String($in); \
         $ent = [Convert]::FromBase64String('{entropy}'); \
         $enc = [System.Security.Cryptography.ProtectedData]::Protect($plain, $ent, [System.Security.Cryptography.DataProtectionScope]::CurrentUser); \
         [Convert]::ToBase64String($enc)"
    );
    let protected_b64 = run_dpapi_powershell(&script, &b64).await?;
    std::fs::write(path, protected_b64)?;
    Ok("dpapi")
}

#[cfg(target_os = "windows")]
async fn get_secret(namespace: &str, key: &str) -> DesktopResult<Option<String>> {
    let path = windows_secret_path(namespace, key)?;
    if !path.is_file() {
        return Ok(None);
    }
    let protected_b64 = std::fs::read_to_string(path)?;
    if protected_b64.trim().is_empty() {
        return Ok(None);
    }
    let entropy = encode_secret_b64(&format!("{SERVICE_PREFIX}{namespace}:{key}"));
    let script = format!(
        "Add-Type -AssemblyName System.Security; \
         $in = [Console]::In.ReadToEnd().Trim(); \
         $enc = [Convert]::FromBase64String($in); \
         $ent = [Convert]::FromBase64String('{entropy}'); \
         $plain = [System.Security.Cryptography.ProtectedData]::Unprotect($enc, $ent, [System.Security.Cryptography.DataProtectionScope]::CurrentUser); \
         [Convert]::ToBase64String($plain)"
    );
    let b64 = run_dpapi_powershell(&script, protected_b64.trim()).await?;
    Ok(Some(decode_secret_b64(&b64)?))
}

#[cfg(target_os = "windows")]
async fn delete_secret(namespace: &str, key: &str) -> DesktopResult<bool> {
    let path = windows_secret_path(namespace, key)?;
    if !path.is_file() {
        return Ok(false);
    }
    std::fs::remove_file(path)?;
    Ok(true)
}

// ---- Linux Secret Service (`secret-tool` stdin) with owner-only `0600` local fallback ----

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn linux_fallback_path(namespace: &str, key: &str) -> DesktopResult<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| crate::resolve_user_home_dir().map(|h| h.join(".local/share")))
        .ok_or_else(|| DesktopError::Plugin {
            code: "secret_path".into(),
            message: "unable to resolve data directory for secrets".into(),
        })?;
    let dir = base.join("pigu").join("secrets");
    std::fs::create_dir_all(&dir)?;
    Ok(dir.join(hashed_entry_filename(namespace, key, "secret")))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
// Async signature matches Linux `secret-tool` path; Android writes synchronously to app-private storage.
#[cfg_attr(target_os = "android", allow(clippy::unused_async))]
async fn set_secret(namespace: &str, key: &str, value: &str) -> DesktopResult<&'static str> {
    let b64 = encode_secret_b64(value);
    #[cfg(not(target_os = "android"))]
    {
        let service = service_name(namespace);
        if let Ok(mut child) = Command::new("secret-tool")
            .args([
                "store",
                "--label",
                &format!("Pigu Plugin Secret ({namespace})"),
                "service",
                &service,
                "account",
                key,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(b64.as_bytes()).await;
                let _ = stdin.shutdown().await;
            }
            if child.wait().await.is_ok_and(|s| s.success()) {
                return Ok("secret-service");
            }
        }
    }

    let path = linux_fallback_path(namespace, key)?;
    write_private_file(&path, &b64)?;
    Ok("local-file")
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
// Async signature matches Linux `secret-tool` path; Android reads synchronously from app-private storage.
#[cfg_attr(target_os = "android", allow(clippy::unused_async))]
async fn get_secret(namespace: &str, key: &str) -> DesktopResult<Option<String>> {
    #[cfg(not(target_os = "android"))]
    {
        let service = service_name(namespace);
        if let Ok(output) = Command::new("secret-tool")
            .args(["lookup", "service", &service, "account", key])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .output()
            .await
            && output.status.success()
        {
            let raw = String::from_utf8_lossy(&output.stdout);
            if !raw.trim().is_empty() {
                return Ok(Some(decode_secret_b64(&raw)?));
            }
        }
    }

    let path = linux_fallback_path(namespace, key)?;
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(path)?;
    if raw.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(decode_secret_b64(&raw)?))
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
// Async signature matches Linux `secret-tool` path; Android deletes synchronously from app-private storage.
#[cfg_attr(target_os = "android", allow(clippy::unused_async))]
async fn delete_secret(namespace: &str, key: &str) -> DesktopResult<bool> {
    let mut deleted = false;
    #[cfg(not(target_os = "android"))]
    {
        let service = service_name(namespace);
        if let Ok(status) = Command::new("secret-tool")
            .args(["clear", "service", &service, "account", key])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            && status.success()
        {
            deleted = true;
        }
    }
    let path = linux_fallback_path(namespace, key)?;
    if path.is_file() {
        std::fs::remove_file(path)?;
        deleted = true;
    }
    Ok(deleted)
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn write_private_file(path: &std::path::Path, content: &str) -> DesktopResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, content)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(path, content)?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn validates_namespaces_keys_and_value_bounds() {
        assert!(validate_namespace("plugin:pigu-meet").is_ok());
        assert!(validate_namespace("plugin:com.acme.chat_v2").is_ok());
        assert!(validate_namespace("").is_err());
        assert!(validate_namespace("../escape").is_err());
        assert!(validate_namespace("bad space").is_err());
        assert!(validate_namespace("bad\nline").is_err());

        assert!(validate_key("oauth/access_token:v1").is_ok());
        assert!(validate_key("").is_err());
        assert!(validate_key("a..b").is_err());
        assert!(validate_key("bad key").is_err());

        assert!(validate_secret_value("pgs_secret_token_123").is_ok());
        let oversized = "x".repeat(MAX_SECRET_BYTES + 1);
        assert!(validate_secret_value(&oversized).is_err());
    }

    #[test]
    fn base64_secret_roundtrips_unicode_and_control_characters() {
        let original = "pgs_token\nwith \"quotes\" and 中文🔐";
        let encoded = encode_secret_b64(original);
        assert!(encoded.bytes().all(|b| b.is_ascii_graphic()));
        assert_eq!(decode_secret_b64(&encoded).unwrap(), original);
    }

    #[test]
    fn hashed_filename_is_deterministic_and_traversal_free() {
        let a = hashed_entry_filename("plugin:pigu-meet", "oauth/token", "dpapi");
        let b = hashed_entry_filename("plugin:pigu-meet", "oauth/token", "dpapi");
        let c = hashed_entry_filename("plugin:pigu-chat", "oauth/token", "dpapi");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert!(!a.contains('/') && !a.contains(".."));
    }
}
