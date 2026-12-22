//! Native QR onboarding flows for Feishu/Lark and Weixin `iLink`.

use std::io::Write as _;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use flate2::Compression;
use flate2::write::GzEncoder;
use pigu_schema::mobile::{
    FeishuQrBeginResponse, FeishuQrPollResponse, WeixinQrBeginResponse, WeixinQrPollResponse,
};
use serde_json::{Value, json};
use url::Url;

use crate::error::{MobileError, MobileResult};

/// Default Feishu China accounts endpoint.
pub const FEISHU_ACCOUNTS_BASE_URL: &str = "https://accounts.feishu.cn";
/// Default Lark International accounts endpoint.
pub const LARK_ACCOUNTS_BASE_URL: &str = "https://accounts.larksuite.com";
/// Default Feishu China `OpenAPI` endpoint.
pub const FEISHU_OPEN_BASE_URL: &str = "https://open.feishu.cn";
/// Default Lark International `OpenAPI` endpoint.
pub const LARK_OPEN_BASE_URL: &str = "https://open.larksuite.com";
/// Default Weixin `iLink` endpoint.
pub const WEIXIN_DEFAULT_BASE_URL: &str = "https://ilinkai.weixin.qq.com";

/// Enriches a Feishu registration URL with gzip-compressed base64url `addons` metadata.
pub fn prepare_feishu_registration_url(raw_url: &str) -> MobileResult<String> {
    let trimmed = raw_url.trim();
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    let addon_config = json!({
        "scopes": ["im:message:send_as_bot"],
        "events": ["im.message.receive_v1"],
        "callbacks": ["card.action.trigger"],
    });
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(addon_config.to_string().as_bytes())?;
    let compressed = encoder.finish()?;
    let encoded_addon = URL_SAFE_NO_PAD.encode(&compressed);

    let mut parsed = Url::parse(trimmed)
        .map_err(|e| MobileError::InvalidInput(format!("invalid Feishu registration URL: {e}")))?;
    let existing: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| !matches!(k.as_ref(), "from" | "tp" | "source" | "addons"))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    {
        let mut qp = parsed.query_pairs_mut();
        qp.clear();
        for (k, v) in existing {
            qp.append_pair(&k, &v);
        }
        qp.append_pair("from", "sdk");
        qp.append_pair("tp", "sdk");
        qp.append_pair("source", "go-sdk/al-ez-server");
        qp.append_pair("addons", &encoded_addon);
    }
    Ok(parsed.to_string())
}

async fn feishu_post_form(
    client: &reqwest::Client,
    base_url: &str,
    params: &[(&str, &str)],
) -> MobileResult<Value> {
    let endpoint = format!(
        "{}/oauth/v1/app/registration",
        base_url.trim_end_matches('/')
    );
    let resp = client
        .post(&endpoint)
        .timeout(Duration::from_secs(15))
        .form(params)
        .send()
        .await
        .map_err(|e| MobileError::Transport(format!("Feishu registration request failed: {e}")))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|e| MobileError::Transport(format!("failed reading Feishu response: {e}")))?;
    serde_json::from_str::<Value>(&text).map_err(|_| {
        let preview: String = text.chars().take(200).collect();
        MobileError::Transport(format!(
            "Feishu registration endpoint returned HTTP {status}: {preview}"
        ))
    })
}

/// Starts a Feishu/Lark `PersonalAgent` QR app registration flow.
pub async fn feishu_qr_begin(
    client: &reqwest::Client,
    base_url: Option<&str>,
) -> MobileResult<FeishuQrBeginResponse> {
    let base = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(FEISHU_ACCOUNTS_BASE_URL);

    let init_resp = feishu_post_form(client, base, &[("action", "init")]).await?;
    if let Some(err) = init_resp
        .get("error")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let desc = init_resp
            .get("error_description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Err(MobileError::Transport(format!(
            "Feishu init failed: {err} ({desc})"
        )));
    }

    let begin_resp = feishu_post_form(
        client,
        base,
        &[
            ("action", "begin"),
            ("archetype", "PersonalAgent"),
            ("auth_method", "client_secret"),
            ("request_user_info", "open_id"),
        ],
    )
    .await?;
    if let Some(err) = begin_resp
        .get("error")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        let desc = begin_resp
            .get("error_description")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Err(MobileError::Transport(format!(
            "Feishu begin failed: {err} ({desc})"
        )));
    }

    let device_code = begin_resp
        .get("device_code")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let verification_url = begin_resp
        .get("verification_uri_complete")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    if device_code.is_empty() || verification_url.is_empty() {
        return Err(MobileError::Transport(
            "Feishu registration response missing device_code or verification_uri_complete".into(),
        ));
    }

    let qr_url = prepare_feishu_registration_url(&verification_url)?;
    let interval = begin_resp
        .get("interval")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
        .unwrap_or(3);
    let expire_in = begin_resp
        .get("expire_in")
        .and_then(Value::as_u64)
        .filter(|&v| v > 0)
        .unwrap_or(300);

    Ok(FeishuQrBeginResponse {
        device_code,
        qr_url,
        verification_url,
        interval,
        expire_in,
        base_url: base.to_owned(),
    })
}

/// Fetches bot display name & `open_id` from Feishu `OpenAPI`.
pub async fn fetch_feishu_bot_info(
    client: &reqwest::Client,
    app_id: &str,
    app_secret: &str,
    open_base_url: &str,
) -> (String, String) {
    let base = open_base_url.trim_end_matches('/');
    let token_resp = client
        .post(format!(
            "{base}/open-apis/auth/v3/tenant_access_token/internal"
        ))
        .timeout(Duration::from_secs(10))
        .json(&json!({ "app_id": app_id, "app_secret": app_secret }))
        .send()
        .await;
    let Ok(resp) = token_resp else {
        return (String::new(), String::new());
    };
    let Ok(token_data) = resp.json::<Value>().await else {
        return (String::new(), String::new());
    };
    let token = token_data
        .get("tenant_access_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if token_data.get("code").and_then(Value::as_i64) != Some(0) || token.is_empty() {
        return (String::new(), String::new());
    }
    let Ok(info_resp) = client
        .get(format!("{base}/open-apis/bot/v3/info/"))
        .timeout(Duration::from_secs(10))
        .bearer_auth(token)
        .send()
        .await
    else {
        return (String::new(), String::new());
    };
    let Ok(info_data) = info_resp.json::<Value>().await else {
        return (String::new(), String::new());
    };
    let name = info_data
        .pointer("/bot/app_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    let open_id = info_data
        .pointer("/bot/open_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    (name, open_id)
}

/// Polls Feishu/Lark QR registration status.
pub async fn feishu_qr_poll(
    client: &reqwest::Client,
    device_code: &str,
    current_base_url: Option<&str>,
) -> MobileResult<FeishuQrPollResponse> {
    let current_base = current_base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(FEISHU_ACCOUNTS_BASE_URL);

    let resp = feishu_post_form(
        client,
        current_base,
        &[("action", "poll"), ("device_code", device_code)],
    )
    .await?;

    let tenant_brand = resp
        .pointer("/user_info/tenant_brand")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let next_base = if tenant_brand == "lark" && current_base != LARK_ACCOUNTS_BASE_URL {
        LARK_ACCOUNTS_BASE_URL
    } else {
        current_base
    };

    let client_id = resp
        .get("client_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let client_secret = resp
        .get("client_secret")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    if !client_id.is_empty() && !client_secret.is_empty() {
        let is_lark = next_base == LARK_ACCOUNTS_BASE_URL || tenant_brand == "lark";
        let open_base = if is_lark {
            LARK_OPEN_BASE_URL
        } else {
            FEISHU_OPEN_BASE_URL
        };
        let (bot_name, _) =
            fetch_feishu_bot_info(client, client_id, client_secret, open_base).await;
        return Ok(FeishuQrPollResponse {
            status: "completed".to_owned(),
            base_url: next_base.to_owned(),
            app_id: Some(client_id.to_owned()),
            app_secret: Some(client_secret.to_owned()),
            owner_open_id: resp
                .pointer("/user_info/open_id")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_owned()),
            bot_name: (!bot_name.is_empty()).then_some(bot_name),
            domain: is_lark.then(|| LARK_OPEN_BASE_URL.to_owned()),
            message: None,
        });
    }

    let err_code = resp
        .get("error")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if err_code.is_empty() || err_code == "authorization_pending" || err_code == "slow_down" {
        return Ok(FeishuQrPollResponse {
            status: "pending".to_owned(),
            base_url: next_base.to_owned(),
            app_id: None,
            app_secret: None,
            owner_open_id: None,
            bot_name: None,
            domain: None,
            message: None,
        });
    }
    if err_code == "access_denied" {
        return Ok(FeishuQrPollResponse {
            status: "denied".to_owned(),
            base_url: next_base.to_owned(),
            app_id: None,
            app_secret: None,
            owner_open_id: None,
            bot_name: None,
            domain: None,
            message: Some(
                resp.get("error_description")
                    .and_then(Value::as_str)
                    .unwrap_or("User denied authorization")
                    .to_owned(),
            ),
        });
    }
    Ok(FeishuQrPollResponse {
        status: "expired".to_owned(),
        base_url: next_base.to_owned(),
        app_id: None,
        app_secret: None,
        owner_open_id: None,
        bot_name: None,
        domain: None,
        message: Some(
            resp.get("error_description")
                .and_then(Value::as_str)
                .unwrap_or(err_code)
                .to_owned(),
        ),
    })
}

/// Starts a Weixin `iLink` QR login flow.
pub async fn weixin_qr_begin(
    client: &reqwest::Client,
    base_url: Option<&str>,
) -> MobileResult<WeixinQrBeginResponse> {
    let base = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(WEIXIN_DEFAULT_BASE_URL)
        .trim_end_matches('/');
    let endpoint = format!("{base}/ilink/bot/get_bot_qrcode?bot_type=3");
    let resp = client
        .get(&endpoint)
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| MobileError::Transport(format!("Weixin get_bot_qrcode failed: {e}")))?;
    let data: Value = resp
        .json()
        .await
        .map_err(|e| MobileError::Transport(format!("Weixin QR response invalid JSON: {e}")))?;
    if let Some(ret) = data.get("ret").and_then(Value::as_i64)
        && ret != 0
    {
        let msg = data
            .get("errmsg")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return Err(MobileError::Transport(format!(
            "Weixin get_bot_qrcode failed (ret={ret}): {msg}"
        )));
    }
    let qrcode_key = data
        .get("qrcode")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned();
    if qrcode_key.is_empty() {
        return Err(MobileError::Transport(
            "Weixin get_bot_qrcode returned empty qrcode".into(),
        ));
    }
    let qr_url = data
        .get("qrcode_img_content")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| qrcode_key.clone(), str::to_owned);

    Ok(WeixinQrBeginResponse { qrcode_key, qr_url })
}

/// Polls Weixin `iLink` QR login status.
pub async fn weixin_qr_poll(
    client: &reqwest::Client,
    qrcode_key: &str,
    base_url: Option<&str>,
) -> MobileResult<WeixinQrPollResponse> {
    let base = base_url
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(WEIXIN_DEFAULT_BASE_URL)
        .trim_end_matches('/');
    let mut endpoint = Url::parse(&format!("{base}/ilink/bot/get_qrcode_status"))
        .map_err(|e| MobileError::InvalidInput(format!("invalid Weixin base URL: {e}")))?;
    endpoint.query_pairs_mut().append_pair("qrcode", qrcode_key);

    let resp = client
        .get(endpoint)
        .header("iLink-App-ClientVersion", "1")
        .timeout(Duration::from_secs(15))
        .send()
        .await
        .map_err(|e| MobileError::Transport(format!("Weixin get_qrcode_status failed: {e}")))?;
    let data: Value = resp
        .json()
        .await
        .map_err(|e| MobileError::Transport(format!("Weixin QR poll invalid JSON: {e}")))?;

    let status = data
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("wait")
        .to_ascii_lowercase();
    if status == "confirmed"
        && let Some(token) = data
            .get("bot_token")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return Ok(WeixinQrPollResponse {
            status: "completed".to_owned(),
            token: Some(token.to_owned()),
            bot_id: data
                .get("ilink_bot_id")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_owned()),
            base_url: Some(
                data.get("baseurl")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(WEIXIN_DEFAULT_BASE_URL)
                    .to_owned(),
            ),
            user_id: data
                .get("ilink_user_id")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_owned()),
        });
    }
    let mapped = match status.as_str() {
        "scaned" | "scanned" => "scanned",
        "expired" => "expired",
        _ => "waiting",
    };
    Ok(WeixinQrPollResponse {
        status: mapped.to_owned(),
        token: None,
        bot_id: None,
        base_url: None,
        user_id: None,
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::io::Read as _;

    use flate2::read::GzDecoder;

    use super::*;

    #[test]
    fn encodes_feishu_registration_addons_as_gzip_base64url() {
        let out = prepare_feishu_registration_url("https://accounts.feishu.cn/register?code=abc")
            .unwrap();
        let parsed = Url::parse(&out).unwrap();
        let pairs: std::collections::BTreeMap<String, String> = parsed
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        assert_eq!(pairs.get("code").map(String::as_str), Some("abc"));
        assert_eq!(pairs.get("from").map(String::as_str), Some("sdk"));
        let addons_b64 = pairs.get("addons").unwrap();
        let gz = URL_SAFE_NO_PAD.decode(addons_b64).unwrap();
        let mut dec = GzDecoder::new(&gz[..]);
        let mut json_str = String::new();
        dec.read_to_string(&mut json_str).unwrap();
        assert!(json_str.contains("im.message.receive_v1"));
    }
}
