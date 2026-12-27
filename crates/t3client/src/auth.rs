//! Sign in to a T3 Code environment's `/mcp` endpoint without a browser.
//!
//! T3 Code lets outside agents use its MCP server through OAuth 2.1 (authorization code + PKCE,
//! dynamic client registration). Interactive clients send the user to an approval page; this module
//! does what the page does, with a pairing code instead of a click. It is the same flow T3 Code
//! itself uses to link one environment to another: upstream `PeerLinks.signIn` in
//! `apps/server/src/peer/PeerLinks.ts`.
//!
//! 1. `GET  /.well-known/t3/environment`: public descriptor (environment id).
//! 2. `POST /oauth/mcp/register`: register a public client (stateless).
//! 3. `POST /oauth/mcp/decision`: approve with the pairing code; the answer is the redirect URL
//!    carrying `code`.
//! 4. `POST /oauth/mcp/token`: exchange code + PKCE verifier for a token.
//!
//! Server side: `apps/server/src/auth/mcpOAuthHttp.ts` (routes) and
//! `apps/server/src/auth/McpOAuth.ts` (validation, `approve`, `exchangeCode`). Get a pairing code on
//! the host with `t3 auth pairing create`, or in the app via Settings -> Sharing & access.

use std::collections::HashMap;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::{Client, RequestBuilder, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::http::{self, AUTH_TIMEOUT, Answer};
use crate::json;
use crate::models::auth::{
    ApprovalRedirect, AuthorizationServerMetadata, McpAccess, McpTokenResult, RegisteredClient,
    T3Credentials, expiry,
};
use crate::models::environment::EnvironmentDescriptor;

/// Label the environment shows for a client that gives none.
pub const DEFAULT_CLIENT_NAME: &str = "t3client-rs";

/// Loopback redirects are accepted for any port (RFC 8252), and nothing has to listen here:
/// `/oauth/mcp/decision` returns the redirect URL in its response body instead of redirecting a
/// browser. Upstream uses the same trick with `http://127.0.0.1/t3code-peer-link`.
const REDIRECT_URI: &str = "http://127.0.0.1/t3client-rs";

const PAIRING_CODE_ALPHABET: &str = "23456789ABCDEFGHJKLMNPQRSTUVWXYZ";
const PAIRING_CODE_LENGTH: usize = 12;

/// How to sign in, for [`pair_with`].
#[derive(Debug, Clone)]
pub struct PairOptions {
    /// Level to approve the client at. Must not exceed what the code grants.
    pub access: McpAccess,
    /// Label the environment shows for this client.
    pub client_name: String,
    /// Client to reuse; a short-lived one is created otherwise.
    pub http_client: Option<Client>,
}

impl Default for PairOptions {
    fn default() -> Self {
        Self {
            access: McpAccess::Auto,
            client_name: DEFAULT_CLIENT_NAME.to_owned(),
            http_client: None,
        }
    }
}

/// Level and canonical form of an app approval code (`AUTO-…`), or `None` for a plain code.
///
/// Approval codes carry their own level; the server applies it whatever the request asks for.
/// Mirrors upstream `parseMcpApprovalCode` (`packages/contracts/src/auth.ts`): matching ignores
/// case and surrounding space, and the canonical code is upper case.
#[must_use]
pub fn parse_approval_code(code: &str) -> Option<(McpAccess, String)> {
    let code = code.trim().to_ascii_uppercase();
    let (prefix, secret) = code.split_once('-')?;
    let access = match prefix {
        "READ" => McpAccess::ReadOnly,
        "SUPERVISED" => McpAccess::ApprovalRequired,
        "EDITS" => McpAccess::AutoAcceptEdits,
        "AUTO" => McpAccess::Auto,
        "FULL" => McpAccess::FullAccess,
        _ => return None,
    };
    let is_secret = secret.len() == PAIRING_CODE_LENGTH
        && secret.chars().all(|c| PAIRING_CODE_ALPHABET.contains(c));
    is_secret.then_some((access, code))
}

fn random<const N: usize>() -> String {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("the operating system has random numbers");
    URL_SAFE_NO_PAD.encode(bytes)
}

pub(crate) async fn send(request: RequestBuilder, what: &str, url: &str) -> Result<Answer> {
    let response = request
        .timeout(AUTH_TIMEOUT)
        .send()
        .await
        .map_err(|error| Error::request(what, url, error))?;
    Answer::read(response, what).await
}

/// Turn an OAuth or approval error body into a readable error.
///
/// `/oauth/mcp/register` and `/oauth/mcp/token` answer RFC 6749 style
/// `{"error", "error_description"}`; `/oauth/mcp/decision` answers
/// `{"_tag": "AuthMcpApprovalError", "message"}`.
fn oauth_error(answer: &Answer, what: &str) -> Error {
    let body = json::parse(&answer.body).unwrap_or_default();
    let detail = ["error_description", "message", "error"]
        .into_iter()
        .find_map(|key| body[key].as_str().filter(|text| !text.is_empty()))
        .map_or_else(|| answer.text(), str::to_owned);
    Error::Auth(format!(
        "{what} failed (HTTP {}): {detail}",
        answer.status.as_u16()
    ))
}

/// Read an environment's public descriptor; needs no credential.
///
/// `base_url` is the environment's origin, such as `http://127.0.0.1:3773`.
///
/// # Errors
///
/// [`Error::Http`] or [`Error::Protocol`] when no T3 Code environment answers there,
/// [`Error::Connection`] when nothing does.
pub async fn fetch_descriptor(base_url: &str) -> Result<EnvironmentDescriptor> {
    descriptor(&http::client()?, &http::origin(base_url)).await
}

pub(crate) async fn descriptor(client: &Client, origin: &str) -> Result<EnvironmentDescriptor> {
    let url = format!("{origin}/.well-known/t3/environment");
    let answer = send(client.get(&url), "environment descriptor", &url).await?;
    if answer.status != StatusCode::OK {
        return Err(answer.unexpected(format!("{url} is not a T3 Code environment")));
    }
    json::decode_auth(&answer.body, "environment descriptor", &answer.url)
}

/// Make sure that the environment `environment_id` answers at `origin`.
pub(crate) async fn check_environment(
    client: &Client,
    origin: &str,
    environment_id: &str,
) -> Result<()> {
    let found = descriptor(client, origin).await?.environment_id;
    if found == environment_id {
        return Ok(());
    }
    Err(Error::Auth(format!(
        "{origin} answered as environment '{found}', expected '{environment_id}'"
    )))
}

async fn metadata(client: &Client, origin: &str) -> Result<AuthorizationServerMetadata> {
    let url = format!("{origin}/.well-known/oauth-authorization-server");
    let answer = send(client.get(&url), "authorization server metadata", &url).await?;
    if answer.status != StatusCode::OK {
        return Err(answer.unexpected("Environment does not offer MCP sign-in"));
    }
    let server: AuthorizationServerMetadata =
        json::decode_auth(&answer.body, "authorization server metadata", &answer.url)?;
    refuse_downgrade(origin, &server)?;
    Ok(server)
}

/// Refuse endpoints that would take an https sign-in to plain http.
///
/// The server derives its endpoints from Host and X-Forwarded-Proto, so behind a TLS proxy that does
/// not send the latter they are `http://`, and codes and tokens would travel unencrypted.
fn refuse_downgrade(origin: &str, server: &AuthorizationServerMetadata) -> Result<()> {
    let is_https = |url: &str| {
        url.get(..6)
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https:"))
    };
    if !is_https(origin) {
        return Ok(());
    }
    let endpoints = [
        Some(&server.registration_endpoint),
        Some(&server.token_endpoint),
        server.revocation_endpoint.as_ref(),
    ];
    match endpoints.into_iter().flatten().find(|url| !is_https(url)) {
        Some(url) => Err(Error::Auth(format!(
            "{origin} names an unencrypted sign-in address ({url}); \
             does its proxy send X-Forwarded-Proto?"
        ))),
        None => Ok(()),
    }
}

/// Sign in to an environment's `/mcp` with a one-time pairing code, at access level `auto`.
///
/// See [`pair_with`].
///
/// # Errors
///
/// As [`pair_with`].
pub async fn pair(base_url: &str, pairing_code: &str) -> Result<T3Credentials> {
    pair_with(base_url, pairing_code, PairOptions::default()).await
}

/// Sign in to an environment's `/mcp` with a one-time pairing code.
///
/// The code is spent by this call. The resulting session shows up in T3 Code under Settings ->
/// Sharing & access with the client name as its label, lasts 30 days, and does not renew.
///
/// Agents only send credentials over `https` or to `localhost`, so use a loopback, Tailscale HTTPS
/// or T3 Connect address. A plain-http LAN address works technically but sends the code
/// unencrypted.
///
/// `base_url` is the environment's origin, such as `http://127.0.0.1:3773`; a trailing `/mcp` (as
/// shown by "Copy MCP URL") is accepted. `pairing_code` comes from `t3 auth pairing create` or the
/// app. An app approval code (`AUTO-…`) fixes the level itself and overrides
/// [`PairOptions::access`]; it is matched case-insensitively and sent in canonical upper case.
///
/// # Errors
///
/// - [`Error::Auth`]: the environment rejected the code or the sign-in, or an https environment
///   names plain http addresses for it.
/// - [`Error::Http`], [`Error::Protocol`]: the address does not answer like a T3 Code environment.
/// - [`Error::Connection`]: the address could not be reached.
pub async fn pair_with(
    base_url: &str,
    pairing_code: &str,
    options: PairOptions,
) -> Result<T3Credentials> {
    let origin = http::origin(base_url);
    let (access, code) = parse_approval_code(pairing_code)
        .unwrap_or_else(|| (options.access, pairing_code.trim().to_owned()));
    let client = options.http_client.map_or_else(http::client, Ok)?;

    let environment = descriptor(&client, &origin).await?;
    let server = metadata(&client, &origin).await?;

    let registration = json!({"client_name": options.client_name, "redirect_uris": [REDIRECT_URI]});
    let url = &server.registration_endpoint;
    let answer = send(
        client.post(url).json(&registration),
        "client registration",
        url,
    )
    .await?;
    if !matches!(answer.status, StatusCode::OK | StatusCode::CREATED) {
        return Err(oauth_error(&answer, "Client registration"));
    }
    let registered: RegisteredClient =
        json::decode_auth(&answer.body, "client registration", &answer.url)?;

    let verifier = random::<32>();
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier));
    let state = random::<16>();
    // `resource` must name this server's `/mcp` (RFC 8707); the server derives its own from Host
    // and X-Forwarded-Proto, so a rewriting proxy breaks this.
    let resource = format!("{origin}/mcp");
    let authorization = authorize(
        &client,
        &origin,
        &json!({
            "authorization": {
                "response_type": "code",
                "client_id": registered.client_id,
                "redirect_uri": REDIRECT_URI,
                "code_challenge": challenge,
                "code_challenge_method": "S256",
                "state": state,
                "resource": resource,
            },
            "decision": {"_tag": "pairing-code", "access": access, "code": code},
        }),
        &state,
    )
    .await?;

    let url = &server.token_endpoint;
    let form = [
        ("grant_type", "authorization_code"),
        ("code", &authorization),
        ("redirect_uri", REDIRECT_URI),
        ("client_id", &registered.client_id),
        ("code_verifier", &verifier),
        ("resource", &resource),
    ];
    let answer = send(client.post(url).form(&form), "token exchange", url).await?;
    if answer.status != StatusCode::OK {
        return Err(oauth_error(&answer, "Token exchange"));
    }
    let token: McpTokenResult = json::decode_auth(&answer.body, "token", &answer.url)?;
    Ok(T3Credentials {
        base_url: origin,
        environment_id: environment.environment_id,
        access_token: token.access_token,
        expires_at: expiry(token.expires_in),
        scopes: token.scope.split_whitespace().map(str::to_owned).collect(),
        access,
        client_id: registered.client_id,
    })
}

/// Approve the authorization with the pairing code; returns the authorization code.
async fn authorize(client: &Client, origin: &str, decision: &Value, state: &str) -> Result<String> {
    let url = format!("{origin}/oauth/mcp/decision");
    let answer = send(client.post(&url).json(decision), "approval", &url).await?;
    if answer.status != StatusCode::OK {
        return Err(oauth_error(&answer, "Approval"));
    }
    let redirect: ApprovalRedirect = json::decode_auth(&answer.body, "approval", &answer.url)?;
    let query = redirect
        .redirect_to
        .split_once('?')
        .map_or("", |(_, query)| query);
    let query = query.split_once('#').map_or(query, |(query, _)| query);
    let mut parameters: HashMap<_, _> = form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    if parameters.get("state").is_some_and(|found| found == state)
        && let Some(code) = parameters.remove("code")
    {
        return Ok(code);
    }
    let reason = parameters
        .remove("error_description")
        .or_else(|| parameters.remove("error"))
        .unwrap_or_else(|| "no code".to_owned());
    Err(Error::Auth(format!("Approval was refused: {reason}")))
}

/// Revoke an MCP access token on the server (RFC 7009, `POST /oauth/mcp/revoke`).
///
/// Returns `true` if the server accepted the revocation, or `false` if the environment does not
/// advertise a `revocation_endpoint` (older servers). With `environment_id`, first verifies that
/// the server at `base_url` is that environment, before sending it the token (guards against
/// reassigned addresses).
///
/// # Errors
///
/// - [`Error::Auth`]: another environment answered, the server refused the revocation, or an https
///   environment names plain http addresses for it.
/// - [`Error::Http`]: the server returned an unexpected HTTP status.
/// - [`Error::Connection`]: the address could not be reached.
pub async fn revoke(
    base_url: &str,
    token: &SecretString,
    environment_id: Option<&str>,
) -> Result<bool> {
    let origin = http::origin(base_url);
    let client = http::client()?;
    if let Some(environment_id) = environment_id {
        check_environment(&client, &origin, environment_id).await?;
    }
    let Some(url) = metadata(&client, &origin).await?.revocation_endpoint else {
        return Ok(false);
    };
    let form = [
        ("token", token.expose_secret()),
        ("token_type_hint", "access_token"),
    ];
    let answer = send(client.post(&url).form(&form), "token revocation", &url).await?;
    if !matches!(answer.status, StatusCode::OK | StatusCode::NO_CONTENT) {
        return Err(oauth_error(&answer, "Token revocation"));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_https_sign_in_never_goes_to_plain_http() {
        let server = |registration: &str, token: &str, revocation: Option<&str>| {
            serde_json::from_value::<AuthorizationServerMetadata>(json!({
                "issuer": "https://box.example",
                "authorization_endpoint": "https://box.example/authorize",
                "registration_endpoint": registration,
                "token_endpoint": token,
                "revocation_endpoint": revocation,
            }))
            .unwrap()
        };
        let (safe, plain) = ("https://box.example/x", "http://box.example/x");
        for bad in [
            server(plain, safe, None),
            server(safe, plain, None),
            server(safe, safe, Some(plain)),
        ] {
            for origin in ["https://box.example", "HTTPS://box.example"] {
                let error = refuse_downgrade(origin, &bad).unwrap_err();
                assert!(matches!(&error, Error::Auth(text) if text.contains(plain)));
            }
            assert!(refuse_downgrade("http://box.example", &bad).is_ok());
        }
        assert!(refuse_downgrade("https://box.example", &server(safe, safe, Some(safe))).is_ok());
        assert!(refuse_downgrade("https://box.example", &server(safe, safe, None)).is_ok());
    }

    #[test]
    fn approval_codes() {
        let parsed = |access, code: &str| Some((access, code.to_owned()));
        for (code, expected) in [
            (
                "AUTO-23456789ABCD",
                parsed(McpAccess::Auto, "AUTO-23456789ABCD"),
            ),
            (
                " full-23456789abcd",
                parsed(McpAccess::FullAccess, "FULL-23456789ABCD"),
            ),
            (
                "SUPERVISED-23456789ABCD",
                parsed(McpAccess::ApprovalRequired, "SUPERVISED-23456789ABCD"),
            ),
            ("AUTO-1111", None),         // wrong length
            ("AUTO-0123456789AB", None), // 0 and 1 are not in the pairing alphabet
            ("23456789ABCD", None),      // a plain pairing code
        ] {
            assert_eq!(parse_approval_code(code), expected, "{code}");
        }
    }
}
