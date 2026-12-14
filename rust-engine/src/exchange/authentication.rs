use hmac::{Hmac, Mac};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use sha2::Sha256;
use std::time::{SystemTime, UNIX_EPOCH};

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct DeltaCredentials {
    pub api_key: String,
    pub api_secret: String,
}

impl std::fmt::Debug for DeltaCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeltaCredentials")
            .field("api_key", &"[REDACTED]")
            .field("api_secret", &"[REDACTED]")
            .finish()
    }
}

impl DeltaCredentials {
    pub fn new(api_key: impl Into<String>, api_secret: impl Into<String>) -> Self {
        Self {
            api_key: api_key.into(),
            api_secret: api_secret.into(),
        }
    }

    pub fn current_timestamp_secs() -> String {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system clock before UNIX_EPOCH")
            .as_secs()
            .to_string()
    }

    /// Computes Delta Exchange v2 REST signature:
    /// HMAC-SHA256(secret, METHOD + TIMESTAMP + PATH + QUERY_STRING + BODY)
    pub fn sign_rest(
        &self,
        method: &str,
        timestamp: &str,
        path: &str,
        query_string: &str,
        body: &str,
    ) -> String {
        let payload = format!(
            "{}{}{}{}{}",
            method.to_ascii_uppercase(),
            timestamp,
            path,
            query_string,
            body
        );
        self.hmac_sha256_hex(&payload)
    }

    /// Computes Delta Exchange WebSocket `key-auth` signature:
    /// HMAC-SHA256(secret, "GET" + TIMESTAMP + "/live")
    pub fn sign_ws_live(&self, timestamp: &str) -> String {
        let payload = format!("GET{timestamp}/live");
        self.hmac_sha256_hex(&payload)
    }

    pub fn build_auth_headers(
        &self,
        method: &str,
        path: &str,
        query_string: &str,
        body: &str,
    ) -> anyhow::Result<HeaderMap> {
        let timestamp = Self::current_timestamp_secs();
        let signature = self.sign_rest(method, &timestamp, path, query_string, body);

        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("api-key"),
            HeaderValue::from_str(&self.api_key)?,
        );
        headers.insert(
            HeaderName::from_static("timestamp"),
            HeaderValue::from_str(&timestamp)?,
        );
        headers.insert(
            HeaderName::from_static("signature"),
            HeaderValue::from_str(&signature)?,
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        headers.insert(
            HeaderName::from_static("accept"),
            HeaderValue::from_static("application/json"),
        );
        Ok(headers)
    }

    fn hmac_sha256_hex(&self, message: &str) -> String {
        let mut mac = HmacSha256::new_from_slice(self.api_secret.as_bytes())
            .expect("HMAC accepts keys of any length");
        mac.update(message.as_bytes());
        hex::encode(mac.finalize().into_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_rest_signature_matches_delta_spec() {
        let creds = DeltaCredentials::new("test_key", "test_secret");
        let sig = creds.sign_rest(
            "POST",
            "1700000000",
            "/v2/orders",
            "",
            r#"{"product_id":27,"size":1}"#,
        );
        let mut mac = HmacSha256::new_from_slice(b"test_secret").unwrap();
        mac.update(br#"POST1700000000/v2/orders{"product_id":27,"size":1}"#);
        let expected = hex::encode(mac.finalize().into_bytes());
        assert_eq!(sig, expected);
    }

    #[test]
    fn test_ws_live_signature() {
        let creds = DeltaCredentials::new("k", "s");
        let sig = creds.sign_ws_live("1700000001");
        let mut mac = HmacSha256::new_from_slice(b"s").unwrap();
        mac.update(b"GET1700000001/live");
        assert_eq!(sig, hex::encode(mac.finalize().into_bytes()));
    }

    #[test]
    fn test_credentials_debug_redacts_secrets() {
        let creds = DeltaCredentials::new("super_secret_key", "super_secret_val");
        let dbg = format!("{creds:?}");
        assert!(!dbg.contains("super_secret_key"));
        assert!(!dbg.contains("super_secret_val"));
    }
}
