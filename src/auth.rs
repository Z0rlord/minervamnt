//! NUT-21: clear authentication (CAT) for operator-protected endpoints.
//!
//! When `[auth] enabled = true`, requests to the configured protected
//! endpoints must carry a `Clear-auth: <CAT>` header whose CAT is a JWT
//! access token issued by the configured OpenID Connect service. The mint
//! verifies the token's signature against the service's JWKS (ES256 or
//! RS256) and checks expiry and issuer. Per the spec's privacy warning,
//! operators SHOULD protect only selected endpoints.

use crate::config::AuthConfig;
use crate::error::{MintError, Result};
use jsonwebtoken::{decode, decode_header, jwk::JwkSet, Algorithm, DecodingKey, Validation};

/// Whether (method, path) is on the protected list. Paths ending in `*`
/// are prefix matches; anything else is an exact match.
pub fn endpoint_is_protected(cfg: &AuthConfig, method: &str, path: &str) -> bool {
    cfg.protected_endpoints.iter().any(|e| {
        e.method.eq_ignore_ascii_case(method)
            && match e.path.strip_suffix('*') {
                Some(prefix) => path.starts_with(prefix),
                None => path == e.path,
            }
    })
}

/// Verify a CAT and return its `sub` claim. `issuer`, when set, must match
/// the token's `iss`.
pub fn validate_cat(token: &str, issuer: Option<&str>, jwks: &JwkSet) -> Result<String> {
    let header = decode_header(token).map_err(|e| MintError::ClearAuthFailed(e.to_string()))?;
    let alg = match header.alg {
        a @ (Algorithm::ES256 | Algorithm::RS256) => a,
        other => {
            return Err(MintError::ClearAuthFailed(format!(
                "unsupported alg: {other:?}"
            )))
        }
    };
    let kid = header
        .kid
        .ok_or_else(|| MintError::ClearAuthFailed("token has no kid".into()))?;
    let jwk = jwks
        .find(&kid)
        .ok_or_else(|| MintError::ClearAuthFailed(format!("unknown kid: {kid}")))?;
    let key = DecodingKey::from_jwk(jwk).map_err(|e| MintError::ClearAuthFailed(e.to_string()))?;
    let mut validation = Validation::new(alg);
    // NUT-21: `aud` is optional (it MAY contain the mint's public key), so
    // it is not required here.
    validation.validate_aud = false;
    if let Some(iss) = issuer {
        validation.set_issuer(&[iss]);
    }
    let data = decode::<serde_json::Value>(token, &key, &validation)
        .map_err(|e| MintError::ClearAuthFailed(e.to_string()))?;
    data.claims
        .get("sub")
        .and_then(|s| s.as_str())
        .map(str::to_string)
        .ok_or_else(|| MintError::ClearAuthFailed("token has no sub".into()))
}

/// Resolve the JWKS for verification: inline config first, otherwise fetch
/// the discovery document and then its `jwks_uri`.
pub async fn resolve_jwks(
    cfg: &AuthConfig,
    client: &reqwest::Client,
) -> Result<(Option<String>, JwkSet)> {
    if let Some(jwks_json) = &cfg.jwks_json {
        let jwks: JwkSet = serde_json::from_str(jwks_json)
            .map_err(|e| MintError::ClearAuthFailed(format!("invalid configured JWKS: {e}")))?;
        return Ok((cfg.issuer.clone(), jwks));
    }
    let discovery_url = cfg.openid_discovery.as_deref().ok_or_else(|| {
        MintError::ClearAuthFailed("no openid_discovery or jwks_json configured".into())
    })?;
    let discovery: serde_json::Value = client
        .get(discovery_url)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| MintError::ClearAuthFailed(format!("OIDC discovery fetch failed: {e}")))?
        .json()
        .await
        .map_err(|e| MintError::ClearAuthFailed(format!("OIDC discovery parse failed: {e}")))?;
    let jwks_uri = discovery
        .get("jwks_uri")
        .and_then(|v| v.as_str())
        .ok_or_else(|| MintError::ClearAuthFailed("discovery document has no jwks_uri".into()))?;
    let issuer = discovery
        .get("issuer")
        .and_then(|v| v.as_str())
        .map(str::to_string);
    let jwks: JwkSet = client
        .get(jwks_uri)
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(|e| MintError::ClearAuthFailed(format!("JWKS fetch failed: {e}")))?
        .json()
        .await
        .map_err(|e| MintError::ClearAuthFailed(format!("JWKS parse failed: {e}")))?;
    Ok((issuer, jwks))
}

/// Process-wide JWKS cache, keyed by discovery URL. Inline `jwks_json`
/// configs bypass the cache (they are already local).
static JWKS_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<String, (Option<String>, JwkSet)>>,
> = std::sync::OnceLock::new();

/// The JWKS (and issuer) for CAT verification, fetched once per OIDC
/// service and cached.
pub async fn jwks_for(cfg: &AuthConfig) -> Result<(Option<String>, JwkSet)> {
    if cfg.jwks_json.is_some() {
        return resolve_jwks(cfg, &reqwest::Client::new()).await;
    }
    let key = cfg.openid_discovery.clone().unwrap_or_default();
    let cache = JWKS_CACHE.get_or_init(std::sync::Mutex::default);
    if let Some(hit) = cache.lock().unwrap().get(&key) {
        return Ok(hit.clone());
    }
    let resolved = resolve_jwks(cfg, &reqwest::Client::new()).await?;
    cache.lock().unwrap().insert(key, resolved.clone());
    Ok(resolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::ProtectedEndpoint;
    use jsonwebtoken::jwk::{Jwk, JwkSet};
    use p256::ecdsa::signature::Signer;
    use p256::ecdsa::{Signature, SigningKey};

    fn b64url(data: &[u8]) -> String {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
            out.push(ALPHABET[(n >> 18) as usize & 63] as char);
            out.push(ALPHABET[(n >> 12) as usize & 63] as char);
            if chunk.len() > 1 {
                out.push(ALPHABET[(n >> 6) as usize & 63] as char);
            }
            if chunk.len() > 2 {
                out.push(ALPHABET[n as usize & 63] as char);
            }
        }
        out
    }

    /// Sign an ES256 CAT with a fresh key; returns (token, JWKS containing
    /// the verifying key).
    fn make_cat(iss: &str, sub: &str, exp: u64) -> (String, JwkSet) {
        let sk = SigningKey::random(&mut rand::thread_rng());
        let vk = sk.verifying_key();
        let point = vk.to_encoded_point(false);
        let jwk: Jwk = serde_json::from_value(serde_json::json!({
            "kty": "EC",
            "crv": "P-256",
            "kid": "test-key",
            "x": b64url(&point.x().unwrap()[..]),
            "y": b64url(&point.y().unwrap()[..]),
        }))
        .unwrap();
        let header = b64url(br#"{"alg":"ES256","typ":"JWT","kid":"test-key"}"#);
        let claims = b64url(
            serde_json::json!({"iss": iss, "sub": sub, "exp": exp})
                .to_string()
                .as_bytes(),
        );
        let input = format!("{header}.{claims}");
        let sig: Signature = sk.sign(input.as_bytes());
        let token = format!("{input}.{}", b64url(&sig.to_bytes()));
        (token, JwkSet { keys: vec![jwk] })
    }

    #[test]
    fn validates_a_good_cat() {
        let exp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 600;
        let (token, jwks) = make_cat("https://issuer.example", "user-1", exp);
        let sub = validate_cat(&token, Some("https://issuer.example"), &jwks).unwrap();
        assert_eq!(sub, "user-1");
    }

    #[test]
    fn rejects_wrong_issuer_and_expired() {
        let exp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 600;
        let (token, jwks) = make_cat("https://issuer.example", "user-1", exp);
        assert!(validate_cat(&token, Some("https://other.example"), &jwks).is_err());

        let (stale, jwks2) = make_cat("https://issuer.example", "user-1", exp - 1200);
        assert!(validate_cat(&stale, Some("https://issuer.example"), &jwks2).is_err());

        // A token signed by an unknown key does not verify.
        let (other, _) = make_cat("https://issuer.example", "user-1", exp);
        assert!(validate_cat(&other, Some("https://issuer.example"), &jwks).is_err());
    }

    #[test]
    fn protected_endpoint_matching() {
        let cfg = AuthConfig {
            enabled: true,
            openid_discovery: None,
            client_id: None,
            issuer: None,
            jwks_json: None,
            protected_endpoints: vec![
                ProtectedEndpoint {
                    method: "POST".into(),
                    path: "/v1/swap".into(),
                },
                ProtectedEndpoint {
                    method: "GET".into(),
                    path: "/v1/mint/*".into(),
                },
            ],
        };
        assert!(endpoint_is_protected(&cfg, "POST", "/v1/swap"));
        assert!(!endpoint_is_protected(&cfg, "GET", "/v1/swap"));
        assert!(endpoint_is_protected(&cfg, "GET", "/v1/mint/bolt11"));
        assert!(endpoint_is_protected(&cfg, "GET", "/v1/mint/quote/bolt12"));
        assert!(!endpoint_is_protected(&cfg, "GET", "/v1/melt/quote/bolt11"));
        assert!(!endpoint_is_protected(&cfg, "GET", "/v1/mint"));
    }
}
