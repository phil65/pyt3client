//! `login`, `login-native`, `logout`, `envs`, and which environment a command uses.

use chrono::{TimeDelta, Utc};
use serde_json::json;
use t3client::models::auth::McpAccess;
use t3client::secrecy::ExposeSecret;
use t3client_testing::{FakeOAuth, OAuthServer, TOKEN};

use crate::support::{Home, credentials, environment, finish, native_credentials};

async fn oauth(environment_id: &str) -> OAuthServer {
    let mut fake = FakeOAuth::default();
    fake.environment_id = environment_id.to_owned();
    fake.label = "box".into();
    fake.start().await
}

#[tokio::test]
async fn login_saves_owner_only_credentials() {
    let (home, server) = (Home::new(), FakeOAuth::default().start().await);
    let output = home
        .run(&["login", &server.url, "PLAINCODE", "--access", "auto"])
        .await
        .ok();
    // The alias comes from the environment's label.
    assert!(
        output.starts_with(&format!(
            "Signed in to test ({}) as auto, valid until ",
            server.url
        )),
        "{output}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.store().path())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let saved = home.store().load().unwrap();
    assert_eq!(saved["test"].access_token.expose_secret(), "mcp-token");
    assert_eq!(saved["test"].environment_id, "env-1");
}

#[tokio::test]
async fn a_refused_code_is_an_auth_error() {
    let (home, server) = (Home::new(), FakeOAuth::default().start().await);
    let refused = home.run(&["login", &server.url, "WRONG"]).await;
    refused.fails(1, "error: auth: ");
    assert!(!refused.stderr.contains("hint"), "{refused:?}");
    assert!(home.store().load().unwrap().is_empty());
}

#[tokio::test]
async fn envs_never_prints_tokens() {
    let home = Home::signed_in("http://t3.test");
    let run = home.run(&["envs", "--json"]).await;
    assert!(!run.stdout.contains(TOKEN));
    assert_eq!(run.json()["home"]["url"], "http://t3.test");
}

#[tokio::test]
async fn an_environment_is_selected() {
    let server = environment(|_| {}).await;
    let home = Home::new();
    let saved = ["home", "work"].map(|alias| (alias.to_owned(), credentials(&server.url)));
    home.store().save(&saved.into()).unwrap();

    home.run(&["projects"]).await.fails(1, "home, work");
    home.run(&["--env", "work", "projects"]).await.ok();
    home.run(&["projects", "--env", "work"]).await.ok();
    for variable in ["T3C_ENV", "PYT3_ENV"] {
        let mut command = home.command(&["projects"]);
        command.env(variable, "home");
        finish(command).await.ok();
    }
    let mut command = home.command(&["projects"]);
    command.env("T3C_ENV", "home").env("PYT3_ENV", "nope");
    finish(command).await.ok();
    home.run(&["--env", "nope", "projects"])
        .await
        .fails(1, "nope");
}

#[tokio::test]
async fn expired_credentials_are_refused_offline() {
    let server = environment(|_| {}).await;
    let home = Home::new();
    let mut expired = credentials(&server.url);
    expired.expires_at = Utc::now() - TimeDelta::days(1);
    home.store()
        .save(&[("home".to_owned(), expired)].into())
        .unwrap();
    let run = home.run(&["projects"]).await;
    run.fails(1, "expired");
    run.fails(1, "t3c login");
    assert!(server.state().requests.is_empty());
}

#[tokio::test]
async fn a_revoked_token_hints_at_login() {
    let server = environment(|_| {}).await;
    let home = Home::new();
    let mut revoked = credentials(&server.url);
    revoked.access_token = "revoked".into();
    home.store()
        .save(&[("home".to_owned(), revoked)].into())
        .unwrap();
    home.run(&["projects"])
        .await
        .fails(1, "hint: Run `t3c login");
}

#[tokio::test]
async fn another_environment_at_the_address_is_refused() {
    let server = environment(|fake| fake.environment_id = Some("env-other".into())).await;
    Home::signed_in(&server.url)
        .run(&["projects"])
        .await
        .fails(1, "env-other");
    assert!(server.state().requests.is_empty());
}

#[tokio::test]
async fn logout_forgets_when_revoking_is_not_possible() {
    let server = environment(|_| {}).await;
    let home = Home::signed_in(&server.url);
    assert!(
        home.run(&["logout"])
            .await
            .ok()
            .starts_with("Forgot home. The token stays valid")
    );
    assert!(home.store().load().unwrap().is_empty());
}

#[tokio::test]
async fn logout_revokes_when_supported() {
    let server = FakeOAuth::default().start().await;
    let home = Home::signed_in(&server.url);
    assert_eq!(
        home.run(&["logout"]).await.ok(),
        "Revoked and forgot home.\n"
    );
    assert_eq!(server.state().revoked_tokens, [TOKEN]);
    assert!(home.store().load().unwrap().is_empty());
}

#[tokio::test]
async fn a_native_sign_in_joins_the_mcp_one_and_logout_forgets_both() {
    let server = FakeOAuth::default().start().await;
    let home = Home::signed_in(&server.url);
    let output = home
        .run(&["login-native", &server.url, "NATIVE"])
        .await
        .ok();
    assert!(
        output.starts_with("Signed in natively to home "),
        "{output}"
    );
    let saved = home.store().load_native().unwrap();
    assert_eq!(saved["home"].access_token.expose_secret(), "native-env-1");
    // The MCP sign-in is kept.
    assert_eq!(
        home.store().load().unwrap()["home"]
            .access_token
            .expose_secret(),
        TOKEN
    );

    let listed = home.run(&["envs", "--json"]).await;
    assert!(!listed.stdout.contains("native-env-1"));
    assert_eq!(listed.json()["home"]["native"]["expired"], false);

    home.run(&["login-native", &server.url, "USED"])
        .await
        .fails(1, "refused");
    home.run(&["logout", "home"]).await.ok();
    assert!(home.store().load().unwrap().is_empty());
    assert!(home.store().load_native().unwrap().is_empty());
}

#[tokio::test]
async fn logout_forgets_a_native_only_sign_in() {
    for arguments in [
        &["logout", "box"][..],
        &["--env", "box", "logout"],
        &["logout"],
    ] {
        let (home, server) = (Home::new(), FakeOAuth::default().start().await);
        let native = native_credentials(&server.url, "n");
        home.store()
            .save_native(&[("box".to_owned(), native)].into())
            .unwrap();
        let output = home.run(arguments).await.ok();
        assert!(
            output.starts_with("Forgot box. The native token stays valid"),
            "{output}"
        );
        assert!(home.store().load_native().unwrap().is_empty());
        // /oauth/mcp/revoke is for MCP tokens only.
        assert!(server.state().revoked_tokens.is_empty());
    }
}

#[tokio::test]
async fn logout_asks_when_mcp_and_native_aliases_differ() {
    let home = Home::signed_in("http://t3.test");
    home.store()
        .save_native(&[("box".to_owned(), native_credentials("http://t3.test", "n"))].into())
        .unwrap();
    home.run(&["logout"]).await.fails(1, "box, home");
    assert_eq!(home.store().load().unwrap().len(), 1);
    assert_eq!(home.store().load_native().unwrap().len(), 1);
}

#[tokio::test]
async fn logout_says_that_the_native_token_is_not_revoked() {
    let server = FakeOAuth::default().start().await;
    let home = Home::signed_in(&server.url);
    home.store()
        .save_native(&[("home".to_owned(), native_credentials(&server.url, "n"))].into())
        .unwrap();
    let output = home.run(&["logout"]).await.ok();
    assert!(
        output.starts_with("Revoked the MCP token and forgot home. The native token stays valid"),
        "{output}"
    );
    assert_eq!(server.state().revoked_tokens, [TOKEN]);
}

#[tokio::test]
async fn envs_lists_native_only_sign_ins() {
    let home = Home::signed_in("http://t3.test");
    home.store()
        .save_native(&[("box".to_owned(), native_credentials("http://t3.test", "n"))].into())
        .unwrap();
    let listed = home.run(&["envs", "--json"]).await.json();
    assert_eq!(
        listed.as_object().unwrap().keys().collect::<Vec<_>>(),
        ["box", "home"]
    );
    assert_eq!(listed["box"]["url"], "http://t3.test");
    assert_eq!(listed["box"]["native"]["expired"], false);
    assert!(listed["home"].get("native").is_none());
    let lines = home.run(&["envs"]).await.ok();
    let [first, second] = lines.lines().collect::<Vec<_>>()[..] else {
        panic!("{lines}")
    };
    assert!(
        first.starts_with("box\thttp://t3.test\t-\tuntil "),
        "{first}"
    );
    assert!(first.ends_with("\t-\tnative"), "{first}");
    assert!(second.ends_with("\tenv-1\t-"), "{second}");
}

/// Two servers with the same label keep separate aliases and don't mix MCP and native.
#[tokio::test]
async fn sign_ins_do_not_silently_overwrite_another_environment() {
    let home = Home::new();
    let (a, b, b_alt, c) = tokio::join!(
        oauth("env-a"),
        oauth("env-b"),
        oauth("env-b"),
        oauth("env-c")
    );
    let environment = |alias: &str| home.store().load().unwrap()[alias].environment_id.clone();

    let login = async |url: &str| home.run(&["login", url, "PLAINCODE"]).await.ok();
    assert!(login(&a.url).await.starts_with("Signed in to box "));
    // Same label, another environment: "box" stays.
    assert!(login(&b.url).await.starts_with("Signed in to box-2 "));
    assert_eq!(
        (environment("box"), environment("box-2")),
        ("env-a".into(), "env-b".into())
    );
    // Signing in to a again updates "box" in place.
    assert!(login(&a.url).await.starts_with("Signed in to box "));
    assert_eq!(home.store().load().unwrap().len(), 2);

    // b at another address still matches by its environment id.
    let native = async |url: &str| home.run(&["login-native", url, "NATIVE"]).await.ok();
    assert!(
        native(&b_alt.url)
            .await
            .starts_with("Signed in natively to box-2 ")
    );
    // c has the label but no MCP sign-in: it must not land on "box".
    assert!(
        native(&c.url)
            .await
            .starts_with("Signed in natively to box-3 ")
    );
    let saved = home.store().load_native().unwrap();
    assert_eq!(saved.keys().collect::<Vec<_>>(), ["box-2", "box-3"]);
    assert_eq!(saved["box-3"].environment_id.as_deref(), Some("env-c"));

    // An explicit --name replaces, and says so.
    let replaced = home
        .run(&["login", &c.url, "PLAINCODE", "--name", "box"])
        .await;
    replaced.fails(0, "note: replaced saved sign-in for 'box'");
    assert_eq!(environment("box"), "env-c");
}

#[tokio::test]
async fn login_without_a_name_keeps_named_and_other_sign_ins() {
    let home = Home::new();
    let (a, b) = tokio::join!(oauth("env-a"), oauth("env-b"));
    let login = async |url: &str, options: &[&str]| {
        let arguments = [&["login", url, "PLAINCODE", "--json"], options].concat();
        home.run(&arguments).await.json()["alias"].clone()
    };
    // A second sign-in for the same environment, with less access.
    assert_eq!(
        login(&a.url, &["--name", "a-readonly", "--access", "read-only"]).await,
        json!("a-readonly")
    );
    assert_eq!(login(&a.url, &[]).await, json!("box"));
    assert_eq!(login(&a.url, &[]).await, json!("box"));
    assert_eq!(
        home.store().load().unwrap()["a-readonly"].access,
        McpAccess::ReadOnly
    );
    // An older version could save the native token of b under the alias of a.
    home.store()
        .update_native("box", Some(&native_credentials(&b.url, "native-b")))
        .unwrap();
    assert_eq!(login(&b.url, &[]).await, json!("box-2"));
    assert_eq!(home.store().load().unwrap()["box"].environment_id, "env-a");
}
