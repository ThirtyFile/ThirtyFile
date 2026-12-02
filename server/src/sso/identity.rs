//! Exchanging the provider's code for the person's identity

use super::*;

/// One HTTP client for every sign-in: it keeps its connections and TLS set-up instead of building them each time
pub(super) fn http() -> Result<reqwest::Client, String> {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c.clone());
    }
    let c = reqwest::Client::builder().timeout(HTTP_TIMEOUT).user_agent("ThirtyFile").build().map_err(|e| e.to_string())?;
    Ok(CLIENT.get_or_init(|| c).clone())
}

pub(super) async fn fetch_identity(provider: &str, cfg: &ProviderConfig, code: &str, p: &Pending) -> Result<Identity, String> {
    let ep = endpoints(provider, cfg);
    let client = http()?;
    let mut params = vec![("grant_type", "authorization_code"), ("code", code), ("redirect_uri", p.redirect_uri.as_str()), ("code_verifier", p.verifier.as_str())];
    let request = client.post(&ep.token).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded").header(header::ACCEPT, "application/json");
    let client_id = cfg.client_id.trim();
    let client_secret = cfg.client_secret.as_str();
    let request = if provider == "oidc" && matches!(cfg.token_endpoint_auth_method, TokenEndpointAuthMethod::ClientSecretBasic) {
        // OAuth 2.0 form-encodes each credential before applying HTTP Basic authentication.
        let id: String = form_urlencoded::byte_serialize(client_id.as_bytes()).collect();
        let secret: String = form_urlencoded::byte_serialize(client_secret.as_bytes()).collect();
        request.basic_auth(id, Some(secret))
    } else {
        params.extend([("client_id", client_id), ("client_secret", client_secret)]);
        request
    };
    let res = request.body(encode(&params)).send().await.map_err(|e| format!("token exchange failed: {e}"))?;
    let status = res.status();
    let token: Value = serde_json::from_str(&res.text().await.map_err(|e| e.to_string())?).map_err(|e| format!("malformed token response: {e}"))?;
    if !status.is_success() || token.get("error").is_some() {
        return Err(format!("token exchange failed ({status}): {}", token.get("error_description").or(token.get("error")).unwrap_or(&Value::Null)));
    }
    if provider == "github" {
        let access = token["access_token"].as_str().ok_or("no access_token received")?;
        return github_identity(&client, &ep, access).await;
    }
    let id_token = token["id_token"].as_str().ok_or("no id_token received")?;
    let claims = verify_id_token(provider, cfg, id_token, &p.nonce)?;
    let text = |k: &str| claims.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    if provider == "microsoft" {
        // oid is the user's stable identifier within the tenant; tid is added to distinguish organizations
        let subject = match (claims.get("tid").and_then(Value::as_str), claims.get("oid").and_then(Value::as_str)) {
            (Some(tid), Some(oid)) => format!("{tid}:{oid}"),
            _ => text("sub"),
        };
        let email = Some(text("email")).filter(|e| e.contains('@')).unwrap_or_else(|| text("preferred_username"));
        let email = if email.contains('@') { email.to_ascii_lowercase() } else { String::new() };
        let email_verified = !email.is_empty() && ms_tenant_is_specific(&cfg.tenant) && ms_email_trusted(&claims);
        Ok(Identity { subject, email_verified, email, name: clean_name(&text("name")), avatar_url: None })
    } else {
        let mut identity = Identity {
            subject: text("sub"),
            email: text("email").to_ascii_lowercase(),
            email_verified: email_verified(&claims),
            name: clean_name(&text("name")),
            avatar_url: None,
        };
        if provider == "oidc" {
            identity.avatar_url = avatar_url(&cfg.issuer, &text("picture"));
            let needs_email = identity.email.is_empty() || !identity.email_verified;
            if !identity.subject.is_empty()
                && (needs_email || identity.name.is_empty() || identity.avatar_url.is_none())
                && let Some(access_token) = token["access_token"].as_str()
                && let Some(profile) = oidc_profile(cfg, access_token, &identity.subject).await
            {
                if needs_email && email_verified(&profile) {
                    identity.email = profile["email"].as_str().unwrap_or_default().to_ascii_lowercase();
                    identity.email_verified = !identity.email.is_empty();
                }
                if identity.name.is_empty() {
                    identity.name = clean_name(profile["name"].as_str().unwrap_or_default());
                }
                if identity.avatar_url.is_none() {
                    identity.avatar_url = avatar_url(&cfg.issuer, profile["picture"].as_str().unwrap_or_default());
                }
            }
        }
        Ok(identity)
    }
}

fn email_verified(claims: &Value) -> bool {
    claims.get("email_verified").is_some_and(|v| v.as_bool() == Some(true) || v.as_str() == Some("true"))
}

/// UserInfo is supplemental. A failed request or a different subject can't change the ID token's identity.
async fn oidc_profile(cfg: &ProviderConfig, access_token: &str, subject: &str) -> Option<Value> {
    let fallback;
    let endpoint = if let Some(endpoint) = cfg.userinfo_url.as_deref() {
        endpoint
    } else {
        // Existing configurations may have cached the other endpoints before UserInfo was supported.
        fallback = oidc_discovery(&cfg.issuer).await.ok()?;
        oidc_userinfo_endpoint(&fallback)?
    };
    if endpoint.is_empty() {
        return None;
    }
    static USERINFO_CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    let client = if let Some(client) = USERINFO_CLIENT.get() {
        client
    } else {
        let client = reqwest::Client::builder().timeout(HTTP_TIMEOUT).user_agent("ThirtyFile").redirect(reqwest::redirect::Policy::none()).build().ok()?;
        USERINFO_CLIENT.get_or_init(|| client)
    };
    let response = client.get(endpoint).bearer_auth(access_token).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let profile: Value = serde_json::from_str(&response.text().await.ok()?).ok()?;
    (profile["sub"].as_str() == Some(subject)).then_some(profile)
}

/// Whether the email of someone signing in through a specific Microsoft tenant can be trusted to match an account. A
/// member's comes from the tenant's own administrator. A guest (B2B) signs in through the tenant too, but their email is
/// set by their own organization, which can enter any address, unless Microsoft says the owner of the email's domain
/// is verified: the optional claim `xms_edov`, which the app registration has to add to the ID token.
pub(super) fn ms_email_trusted(claims: &Value) -> bool {
    let yes = |v: &Value| v.as_bool() == Some(true) || v.as_i64() == Some(1) || v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("true") || s == "1");
    if claims.get("xms_edov").is_some_and(yes) {
        return true;
    }
    let tid = claims.get("tid").and_then(Value::as_str).unwrap_or_default();
    // `acct` (an optional claim) is 1 for guests; `idp` names the organization that signed the person in when it isn't
    // the tenant itself (`https://sts.windows.net/<their tenant>/`, or `live.com` for a personal account), and is
    // missing for members
    let guest = claims.get("acct").is_some_and(yes)
        || claims.get("idp").and_then(Value::as_str).is_some_and(|idp| tid.is_empty() || !idp.trim_end_matches('/').split('/').any(|part| part == tid));
    !guest
}

/// Checks the ID token's claims. The token was obtained by the server directly from the provider over TLS (not relayed by the browser),
/// so per OpenID Connect Core 3.1.3.7 TLS can authenticate the issuer without separately verifying the signature
pub(super) fn verify_id_token(provider: &str, cfg: &ProviderConfig, token: &str, nonce: &str) -> Result<Value, String> {
    let payload = token.split('.').nth(1).ok_or("malformed id_token")?;
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let client_id = cfg.client_id.trim();
    let aud_ok = match &claims["aud"] {
        Value::String(a) => a == client_id,
        Value::Array(list) => list.iter().any(|a| a.as_str() == Some(client_id)),
        _ => false,
    };
    if !aud_ok {
        return Err("id_token aud mismatch".into());
    }
    if claims["exp"].as_i64().is_none_or(|exp| exp < now() - 60) {
        return Err("id_token expired".into());
    }
    if claims["nonce"].as_str() != Some(nonce) {
        return Err("id_token nonce mismatch".into());
    }
    let iss = claims["iss"].as_str().unwrap_or_default();
    let iss_ok = cfg!(test)
        || match provider {
            "google" => iss == "https://accounts.google.com" || iss == "accounts.google.com",
            "oidc" => !cfg.issuer.is_empty() && iss.trim_end_matches('/') == cfg.issuer,
            _ => iss.starts_with("https://login.microsoftonline.com/") && iss.ends_with("/v2.0"),
        };
    if !iss_ok {
        return Err(format!("id_token issuer mismatch: {iss}"));
    }
    Ok(claims)
}

pub(super) async fn github_identity(client: &reqwest::Client, ep: &Endpoints, access: &str) -> Result<Identity, String> {
    let get = |url: String| client.get(url).header(header::AUTHORIZATION, format!("Bearer {access}")).header(header::ACCEPT, "application/vnd.github+json").send();
    let user: Value =
        serde_json::from_str(&get(ep.user.clone()).await.map_err(|e| e.to_string())?.text().await.map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let subject = user["id"].as_i64().map(|i| i.to_string()).ok_or("GitHub returned no user id")?;
    let emails: Value =
        serde_json::from_str(&get(ep.emails.clone()).await.map_err(|e| e.to_string())?.text().await.map_err(|e| e.to_string())?).unwrap_or(Value::Null);
    // Only use the primary email that GitHub has verified
    let email = emails
        .as_array()
        .and_then(|list| list.iter().find(|e| e["primary"].as_bool() == Some(true) && e["verified"].as_bool() == Some(true)))
        .and_then(|e| e["email"].as_str())
        .map(str::to_ascii_lowercase);
    let name = clean_name(user["name"].as_str().or(user["login"].as_str()).unwrap_or_default());
    Ok(Identity { subject, email_verified: email.is_some(), email: email.unwrap_or_default(), name, avatar_url: None })
}
