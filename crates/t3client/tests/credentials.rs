//! The credentials file: format, mode and concurrent writers.

use std::collections::BTreeMap;
use std::fs;

use serde_json::{Value, json};
use t3client::credentials::{CredentialStore, default_alias, select};
use t3client::models::auth::McpAccess;
use t3client::secrecy::ExposeSecret;
use t3client::{Error, SignIn, T3Credentials, T3NativeCredentials};

fn credentials(index: usize, token: &str) -> T3Credentials {
    T3Credentials {
        base_url: format!("http://host{index}.test"),
        environment_id: format!("env-{index}"),
        access_token: token.into(),
        expires_at: "2027-01-01T12:00:00.123456Z".parse().unwrap(),
        scopes: vec!["orchestration:read".into()],
        access: McpAccess::ReadOnly,
        client_id: "c".into(),
    }
}

fn native(index: usize) -> T3NativeCredentials {
    T3NativeCredentials {
        base_url: format!("http://host{index}.test"),
        access_token: "n".into(),
        expires_at: "2027-01-01T00:00:00Z".parse().unwrap(),
        scopes: Vec::new(),
        environment_id: None,
    }
}

fn store() -> (tempfile::TempDir, CredentialStore) {
    let directory = tempfile::tempdir().unwrap();
    let store = CredentialStore::at(directory.path().join("pyt3client/credentials.json"));
    (directory, store)
}

/// The layout pyt3client 0.12 writes (`model_dump_json(indent=2)`).
const PYT3CLIENT_FILE: &str = r#"{
  "version": 1,
  "environments": {
    "home": {
      "base_url": "http://host1.test",
      "environment_id": "env-1",
      "access_token": "secret",
      "expires_at": "2027-01-01T12:00:00.123456Z",
      "scopes": [
        "orchestration:read"
      ],
      "access": "read-only",
      "client_id": "c"
    }
  },
  "native": {
    "home": {
      "base_url": "http://host1.test",
      "access_token": "n",
      "expires_at": "2027-01-01T00:00:00Z",
      "scopes": [],
      "environment_id": null
    }
  }
}
"#;

#[test]
fn the_file_is_the_one_pyt3client_writes() {
    let (_directory, store) = store();
    store
        .update("home", Some(&credentials(1, "secret")))
        .unwrap();
    store.update_native("home", Some(&native(1))).unwrap();
    assert_eq!(fs::read_to_string(store.path()).unwrap(), PYT3CLIENT_FILE);

    fs::write(store.path(), PYT3CLIENT_FILE).unwrap();
    let saved = store.load().unwrap();
    assert_eq!(saved["home"].access_token.expose_secret(), "secret");
    assert_eq!(saved["home"].access, McpAccess::ReadOnly);
    assert!(!saved["home"].is_expired());
    assert_eq!(store.load_native().unwrap()["home"].environment_id, None);
}

#[cfg(unix)]
#[test]
fn only_the_owner_can_read_it() {
    use std::os::unix::fs::PermissionsExt;

    let (_directory, store) = store();
    let mode = |path: &std::path::Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    store.update("home", Some(&credentials(1, "x"))).unwrap();
    fs::set_permissions(store.path(), fs::Permissions::from_mode(0o644)).unwrap();
    store.update("work", Some(&credentials(2, "x"))).unwrap();
    assert_eq!(mode(store.path()), 0o600);
    assert_eq!(mode(store.path().parent().unwrap()), 0o700);
}

#[test]
fn files_of_other_versions() {
    let (_directory, store) = store();
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    // Written before native sign-ins existed.
    fs::write(store.path(), r#"{"version": 1, "environments": {}}"#).unwrap();
    assert!(store.load_native().unwrap().is_empty());
    // Fields and tables this version does not know survive.
    let entry = json!({"base_url": "http://a", "new_field": 1});
    let file = json!({"version": 1, "environments": {"a": entry}, "native": {}, "later": [1]});
    fs::write(store.path(), file.to_string()).unwrap();
    store.update_native("b", Some(&native(1))).unwrap();
    let written: Value = serde_json::from_str(&fs::read_to_string(store.path()).unwrap()).unwrap();
    assert_eq!(
        (&written["environments"]["a"], &written["later"]),
        (&entry, &json!([1]))
    );
}

#[test]
fn broken_files_are_store_errors_without_tokens() {
    let (_directory, store) = store();
    fs::create_dir_all(store.path().parent().unwrap()).unwrap();
    for content in [
        "SECRET",
        r#"{"version": 1, "environments": {"a": "SECRET"}}"#,
        r#"{"version": 1, "environments": {"a": {"base_url": "x", "access_token": ["SECRET"]}}}"#,
    ] {
        fs::write(store.path(), content).unwrap();
        let error = store.load().unwrap_err();
        assert!(
            matches!(error, Error::Store(_)) && !error.to_string().contains("SECRET"),
            "{error}"
        );
        assert!(!format!("{error:?}").contains("SECRET"));
    }
}

/// Writers don't share a temporary file: no failed rename, no corrupt store.
#[test]
fn concurrent_saves() {
    let (_directory, store) = store();
    std::thread::scope(|scope| {
        for index in 0..8 {
            let store = &store;
            scope.spawn(move || {
                let token = "x".repeat(1 + index * 997 % 5000);
                let entry = BTreeMap::from([(format!("env{index}"), credentials(index, &token))]);
                for _ in 0..30 {
                    store.save(&entry).unwrap();
                }
            });
        }
    });
    assert_eq!(store.load().unwrap().len(), 1);
    let left: Vec<_> = fs::read_dir(store.path().parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left.len(), 2, "{left:?}"); // the store and its lock
}

/// Concurrent updates (MCP and native) don't overwrite each other's sign-ins.
#[test]
fn concurrent_sign_ins_are_all_kept() {
    let (_directory, store) = store();
    std::thread::scope(|scope| {
        for index in 0..16 {
            let store = &store;
            scope.spawn(move || {
                let alias = format!("env{index}");
                if index % 2 == 0 {
                    store
                        .update(&alias, Some(&credentials(index, "x")))
                        .unwrap();
                } else {
                    store.update_native(&alias, Some(&native(index))).unwrap();
                }
            });
        }
    });
    assert_eq!(
        (
            store.load().unwrap().len(),
            store.load_native().unwrap().len()
        ),
        (8, 8)
    );
    store.update("env0", None).unwrap();
    store.update_native("env1", None).unwrap();
    assert!(!store.load().unwrap().contains_key("env0"));
    assert!(!store.load_native().unwrap().contains_key("env1"));
    store.save(&BTreeMap::new()).unwrap();
    assert_eq!(store.load_native().unwrap().len(), 7);
}

#[test]
fn selection_and_aliases() {
    let mut saved = BTreeMap::new();
    assert!(
        select(&saved, None)
            .unwrap_err()
            .to_string()
            .contains("No environment saved")
    );
    saved.insert("home".to_owned(), 1);
    assert_eq!(select(&saved, None).unwrap(), ("home", &1));
    saved.insert("work".to_owned(), 2);
    assert!(
        select(&saved, None)
            .unwrap_err()
            .to_string()
            .contains("home, work")
    );
    assert_eq!(select(&saved, Some("work")).unwrap(), ("work", &2));
    assert!(
        select(&saved, Some("nope"))
            .unwrap_err()
            .to_string()
            .contains("'nope'")
    );

    assert_eq!(default_alias(" Phil's Box ", "http://x"), "phil-s-box");
    assert_eq!(default_alias("a- b", "http://x"), "a--b");
    assert_eq!(
        default_alias("\u{1f680}", "http://host.test:3773"),
        "host.test"
    );
    assert_eq!(default_alias("", "nonsense"), "t3");
}
