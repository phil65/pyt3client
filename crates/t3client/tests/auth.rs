//! Headless MCP sign-in against a fake environment that checks the OAuth flow.

use serde_json::json;
use t3client::models::auth::McpAccess;
use t3client::secrecy::{ExposeSecret, SecretString};
use t3client::{Error, PairOptions, T3Credentials, fetch_descriptor, pair, pair_with, revoke};
use t3client_testing::{FakeOAuth, Reply, TestServer};

async fn pair_at(url: &str, code: &str, access: McpAccess) -> t3client::Result<T3Credentials> {
    pair_with(
        url,
        code,
        PairOptions {
            access,
            ..PairOptions::default()
        },
    )
    .await
}

#[tokio::test]
async fn pair_with_a_plain_code() {
    let server = FakeOAuth::default().start().await;
    let credentials = pair_at(
        &format!("{}/mcp", server.url),
        "PLAINCODE",
        McpAccess::ReadOnly,
    )
    .await
    .unwrap();
    assert_eq!(credentials.base_url, server.url);
    assert_eq!(credentials.environment_id, "env-1");
    assert_eq!(credentials.access_token.expose_secret(), "mcp-token");
    assert_eq!(
        credentials.scopes,
        ["orchestration:read", "orchestration:operate"]
    );
    assert_eq!(credentials.access, McpAccess::ReadOnly);
    let days = (credentials.expires_at - chrono::Utc::now()).num_hours();
    assert_eq!(days, 30 * 24 - 1);
    assert_eq!(
        server.state().decisions[0]["decision"],
        json!({"_tag": "pairing-code", "access": "read-only", "code": "PLAINCODE"})
    );
}

#[tokio::test]
async fn an_approval_code_sets_its_own_level() {
    let server = FakeOAuth::default().start().await;
    let credentials = pair_at(&server.url, " auto-23456789abcd ", McpAccess::ReadOnly)
        .await
        .unwrap();
    assert_eq!(credentials.access, McpAccess::Auto);
    // Sent in the canonical upper-case form, as upstream parseMcpApprovalCode returns it.
    assert_eq!(
        server.state().decisions[0]["decision"],
        json!({"_tag": "pairing-code", "access": "auto", "code": "AUTO-23456789ABCD"})
    );
}

#[tokio::test]
async fn a_rejected_code_is_an_auth_error() {
    let server = FakeOAuth::default().start().await;
    let error = pair(&server.url, "WRONG").await.unwrap_err();
    assert!(
        matches!(&error, Error::Auth(message) if message.contains("That code is not valid")),
        "{error}"
    );
}

#[tokio::test]
async fn revoke_sends_the_token_to_the_revocation_endpoint() {
    let server = FakeOAuth::default().start().await;
    assert!(
        revoke(&server.url, &SecretString::from("mcp-token"), Some("env-1"))
            .await
            .unwrap()
    );
    assert_eq!(server.state().revoked_tokens, ["mcp-token"]);
}

#[tokio::test]
async fn revoke_is_false_when_the_server_has_no_endpoint() {
    let server = FakeOAuth::default().start().await;
    server.state().supports_revocation = false;
    assert!(
        !revoke(&server.url, &SecretString::from("mcp-token"), None)
            .await
            .unwrap()
    );
    assert!(server.state().revoked_tokens.is_empty());
}

#[tokio::test]
async fn revoke_refuses_another_environment() {
    let server = FakeOAuth::default().start().await;
    let error = revoke(
        &server.url,
        &SecretString::from("mcp-token"),
        Some("other-env"),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(&error, Error::Auth(message) if message.contains("answered as environment")),
        "{error}"
    );
    assert!(server.state().revoked_tokens.is_empty());
}

#[tokio::test]
async fn an_address_without_t3_code() {
    let server = TestServer::start(|_| Reply::text(404, "text/html", "<html>")).await;
    let error = fetch_descriptor(&server.url).await.unwrap_err();
    assert!(
        matches!(&error, Error::Http { status: 404, body, .. } if body == "<html>"),
        "{error}"
    );
    let page = TestServer::start(|_| Reply::text(200, "text/html", "<html>")).await;
    assert!(matches!(
        fetch_descriptor(&page.url).await.unwrap_err(),
        Error::Protocol(_)
    ));
    let unused = TestServer::unused_url().await;
    let error = fetch_descriptor(&unused).await.unwrap_err();
    assert!(
        matches!(error, Error::Connection { .. }) && error.to_string().contains(&unused),
        "{error}"
    );
}

/// pyt3client quotes the whole token response in its error here.
#[tokio::test]
async fn an_unreadable_token_response_does_not_leak_the_token() {
    let oauth = FakeOAuth::default().start().await;
    let upstream = oauth.url.clone();
    let server = TestServer::start(move |request| match request.path.as_str() {
        "/token" => Reply::json(
            200,
            &json!({"access_token": "SUPER-SECRET", "token_type": "Bearer", "expires_in": 1}),
        ),
        "/.well-known/oauth-authorization-server" => Reply::json(
            200,
            &json!({"token_endpoint": format!("http://{}/token", request.header("host").unwrap()),
                "registration_endpoint": format!("{upstream}/oauth/mcp/register")}),
        ),
        "/oauth/mcp/decision" => {
            let state = request.json()["authorization"]["state"]
                .as_str()
                .unwrap()
                .to_owned();
            Reply::json(
                200,
                &json!({"redirectTo": format!("http://127.0.0.1/x?code=c&state={state}")}),
            )
        }
        _ => Reply::json(200, &t3client_testing::descriptor("env-1")),
    })
    .await;
    let error = pair(&server.url, "PLAINCODE").await.unwrap_err();
    assert!(
        matches!(&error, Error::Protocol(message) if message.contains("missing field `scope`")),
        "{error}"
    );
    assert!(!format!("{error} {error:?}").contains("SUPER-SECRET"));
}

#[test]
fn debug_output_hides_tokens() {
    let credentials: T3Credentials = serde_json::from_value(json!({
        "base_url": "http://t3.test",
        "environment_id": "env-1",
        "access_token": "SUPER-SECRET",
        "expires_at": "2027-01-01T00:00:00Z",
        "scopes": [],
        "access": "auto",
        "client_id": "c",
    }))
    .unwrap();
    assert!(!format!("{credentials:?}").contains("SUPER-SECRET"));
    let client = t3client::T3Client::builder_from(&credentials);
    assert!(
        !format!(
            "{client:?} {:?}",
            t3client::T3Client::from_credentials(&credentials)
        )
        .contains("SUPER-SECRET")
    );
}
