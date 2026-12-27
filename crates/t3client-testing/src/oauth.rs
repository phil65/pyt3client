use std::sync::{Arc, Mutex, MutexGuard};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{Reply, Request, TestServer};

/// Validates each sign-in step the way `apps/server/src/auth/McpOAuth.ts` does.
///
/// `PLAINCODE` and `AUTO-23456789ABCD` are valid pairing codes, `NATIVE` a valid native pairing
/// token.
pub struct FakeOAuth {
    pub environment_id: String,
    pub label: String,
    pub decisions: Vec<Value>,
    pub revoked_tokens: Vec<String>,
    pub supports_revocation: bool,
    challenge: Option<String>,
}

impl Default for FakeOAuth {
    fn default() -> Self {
        Self {
            environment_id: "env-1".into(),
            label: "test".into(),
            decisions: Vec::new(),
            revoked_tokens: Vec::new(),
            supports_revocation: true,
            challenge: None,
        }
    }
}

impl FakeOAuth {
    fn handle(&mut self, base_url: &str, request: &Request) -> Reply {
        match (request.method.as_str(), request.path.as_str()) {
            ("GET", "/.well-known/t3/environment") => Reply::json(
                200,
                &json!({
                    "environmentId": self.environment_id,
                    "label": self.label,
                    "platform": {"os": "linux", "arch": "x64"},
                    "serverVersion": "test",
                    "capabilities": {"mcpApprovalCodes": true},
                }),
            ),
            ("GET", "/.well-known/oauth-authorization-server") => {
                let mut metadata = json!({
                    "issuer": base_url,
                    "authorization_endpoint": format!("{base_url}/oauth/mcp/authorize"),
                    "token_endpoint": format!("{base_url}/oauth/mcp/token"),
                    "registration_endpoint": format!("{base_url}/oauth/mcp/register"),
                    "scopes_supported": ["orchestration:read", "orchestration:operate"],
                });
                if self.supports_revocation {
                    metadata["revocation_endpoint"] = json!(format!("{base_url}/oauth/mcp/revoke"));
                }
                Reply::json(200, &metadata)
            }
            ("POST", "/oauth/mcp/register") => {
                let body = request.json();
                Reply::json(
                    201,
                    &json!({
                        "client_id": "client-1",
                        "client_name": body["client_name"],
                        "redirect_uris": body["redirect_uris"],
                    }),
                )
            }
            ("POST", "/oauth/mcp/decision") => self.decide(base_url, &request.json()),
            ("POST", "/oauth/mcp/token") => {
                let form = request.form();
                let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(&form["code_verifier"]));
                if self.challenge != Some(challenge) || form["code"] != "auth-code" {
                    return Reply::json(
                        400,
                        &json!({"error": "invalid_grant", "error_description": "PKCE mismatch"}),
                    );
                }
                Reply::json(
                    200,
                    &json!({
                        "access_token": "mcp-token",
                        "token_type": "Bearer",
                        "expires_in": 2_592_000,
                        "scope": "orchestration:read orchestration:operate",
                    }),
                )
            }
            ("POST", "/oauth/mcp/revoke") => {
                self.revoked_tokens.extend(request.form().remove("token"));
                Reply::status(200)
            }
            ("POST", "/oauth/token") => {
                if request.form()["subject_token"] != "NATIVE" {
                    return Reply::json(400, &json!({"error": "invalid_grant"}));
                }
                Reply::json(
                    200,
                    &json!({
                        "access_token": format!("native-{}", self.environment_id),
                        "expires_in": 3600,
                        "scope": "orchestration:read",
                    }),
                )
            }
            (method, path) => Reply::text(404, "text/plain", &format!("{method} {path}")),
        }
    }

    fn decide(&mut self, base_url: &str, body: &Value) -> Reply {
        self.decisions.push(body.clone());
        let authorization = &body["authorization"];
        if authorization["code_challenge_method"] != "S256"
            || authorization["resource"] != format!("{base_url}/mcp")
        {
            return Reply::json(
                400,
                &json!({"_tag": "AuthMcpApprovalError", "message": "Bad authorization."}),
            );
        }
        if !["PLAINCODE", "AUTO-23456789ABCD"]
            .contains(&body["decision"]["code"].as_str().unwrap_or_default())
        {
            return Reply::json(
                400,
                &json!({"_tag": "AuthMcpApprovalError", "message": "That code is not valid."}),
            );
        }
        self.challenge = authorization["code_challenge"].as_str().map(str::to_owned);
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("code", "auth-code")
            .append_pair("state", authorization["state"].as_str().unwrap_or_default())
            .finish();
        let redirect = authorization["redirect_uri"].as_str().unwrap_or_default();
        Reply::json(200, &json!({"redirectTo": format!("{redirect}?{query}")}))
    }

    /// Serve this environment on a loopback port.
    pub async fn start(self) -> OAuthServer {
        let state = Arc::new(Mutex::new(self));
        let shared = Arc::clone(&state);
        let server = TestServer::start(move |request| {
            let base_url = format!("http://{}", request.header("host").unwrap_or_default());
            shared.lock().expect("no panic").handle(&base_url, &request)
        })
        .await;
        OAuthServer {
            url: server.url.clone(),
            state,
            _server: server,
        }
    }
}

/// A running [`FakeOAuth`].
pub struct OAuthServer {
    pub url: String,
    state: Arc<Mutex<FakeOAuth>>,
    _server: TestServer,
}

impl OAuthServer {
    /// The environment, to look at what it got or to change it.
    pub fn state(&self) -> MutexGuard<'_, FakeOAuth> {
        self.state.lock().expect("no panic")
    }
}
