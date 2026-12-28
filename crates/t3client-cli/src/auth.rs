//! Auth and saved environments: `login`, `login-native`, `logout`, `envs`.

use std::collections::BTreeMap;

use clap::Subcommand;
use serde_json::{Value, json};
use t3client::credentials::{CredentialStore, default_alias, select};
use t3client::models::auth::McpAccess;
use t3client::native::{NativeSignInOptions, sign_in_native_with};
use t3client::{
    Error, PairOptions, SignIn, T3Credentials, T3NativeCredentials, fetch_descriptor, pair_with,
    revoke,
};

use crate::common::{Context, EXIT_OK, Failure, Outcome, Output, literal, note, say, say_json};

const NATIVE_TOKEN_STAYS: &str = "The native token stays valid until revoked in T3 Code.";

#[derive(Subcommand)]
pub enum Command {
    /// Sign in with a one-time pairing code and save the token.
    Login {
        /// Environment address, e.g. https://host:3773.
        url: String,
        /// Code from `t3 auth pairing create`.
        pairing_code: String,
        /// What this CLI may do. App approval codes (AUTO-…) set their own.
        #[arg(long, default_value = "auto", value_parser = literal::<McpAccess>(McpAccess::VALUES))]
        access: McpAccess,
        /// Alias to save it as (default: its label).
        #[arg(long)]
        name: Option<String>,
        /// Label the environment shows for this sign-in.
        #[arg(long, default_value = "pyt3")]
        client_name: String,
        #[command(flatten)]
        output: Output,
    },
    /// Sign in to the native WebSocket RPC (live streaming, approvals) and save the token.
    ///
    /// The native surface rejects MCP tokens, so this is a second sign-in, kept under the same alias
    /// as the environment's MCP one.
    LoginNative {
        /// Environment address, e.g. https://host:3773.
        url: String,
        /// Token from `t3 auth pairing create` (not an MCP code).
        pairing_token: String,
        /// Alias to save it as (default: the MCP sign-in of this URL, or its label).
        #[arg(long)]
        name: Option<String>,
        /// Label the environment shows for this sign-in.
        #[arg(long, default_value = "pyt3")]
        client_name: String,
        #[command(flatten)]
        output: Output,
    },
    /// Revoke the MCP token (when supported and reachable) and forget a saved sign-in.
    ///
    /// Forgets the native sign-in too; its token stays valid until you revoke it in T3 Code.
    Logout {
        /// Environment to forget (default: --env or the only one).
        alias: Option<String>,
    },
    /// List saved environments (never prints tokens).
    Envs {
        #[command(flatten)]
        output: Output,
    },
}

/// Both kinds of saved sign-ins.
struct Saved {
    mcp: BTreeMap<String, T3Credentials>,
    native: BTreeMap<String, T3NativeCredentials>,
}

impl Saved {
    fn load(store: &CredentialStore) -> Result<Self, Failure> {
        Ok(Self {
            mcp: store.load()?,
            native: store.load_native()?,
        })
    }

    /// Every saved sign-in, the MCP ones first.
    fn all(&self) -> impl Iterator<Item = (&String, &dyn SignIn)> {
        let mcp = self
            .mcp
            .iter()
            .map(|(alias, saved)| (alias, saved as &dyn SignIn));
        mcp.chain(
            self.native
                .iter()
                .map(|(alias, saved)| (alias, saved as &dyn SignIn)),
        )
    }

    /// One sign-in per alias, the MCP one if there are two.
    fn by_alias(&self) -> BTreeMap<String, &dyn SignIn> {
        let mut entries = BTreeMap::new();
        for (alias, saved) in self.all() {
            entries.entry(alias.clone()).or_insert(saved);
        }
        entries
    }

    /// Existing sign-in at `alias` belonging to another environment than `new`.
    fn conflict(&self, alias: &str, new: &dyn SignIn) -> Option<&dyn SignIn> {
        self.all()
            .find(|(name, saved)| *name == alias && !is_same_environment(*saved, new))
            .map(|(_, saved)| saved)
    }

    /// Reuse an existing alias for this environment, else pick a free suffixed alias.
    ///
    /// With `keep_named`, an MCP sign-in saved with `--name` is not replaced: it can be a second one
    /// for the same environment, with another access level.
    fn pick_alias(&self, base: &str, new: &dyn SignIn, keep_named: bool) -> String {
        let is_free = |alias: &str| self.conflict(alias, new).is_none();
        let is_default = |alias: &str| {
            alias.strip_prefix(base).is_some_and(|suffix| {
                let number = suffix.strip_prefix('-').unwrap_or_default();
                suffix.is_empty()
                    || !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            })
        };
        let mut same: Vec<&String> = self
            .all()
            .filter(|(alias, saved)| is_same_environment(*saved, new) && is_free(alias))
            .map(|(alias, _)| alias)
            .collect();
        same.sort_by_key(|alias| !is_default(alias));
        let reused = same
            .into_iter()
            .find(|alias| !keep_named || !self.mcp.contains_key(*alias) || is_default(alias));
        if let Some(alias) = reused {
            return alias.clone();
        }
        let mut suffixed = (2..).map(|number| format!("{base}-{number}"));
        if is_free(base) {
            base.to_owned()
        } else {
            suffixed.find(|alias| is_free(alias)).expect("a free alias")
        }
    }

    /// Where to save `new`: the alias asked for, or one picked from the environment's label.
    fn alias_for(
        &self,
        name: Option<String>,
        label: &str,
        new: &dyn SignIn,
        keep_named: bool,
    ) -> String {
        let Some(name) = name else {
            return self.pick_alias(&default_alias(label, new.base_url()), new, keep_named);
        };
        if let Some(replaced) = self.conflict(&name, new) {
            note(&format!(
                "note: replaced saved sign-in for '{name}' ({}).",
                replaced.base_url()
            ));
        }
        name
    }
}

fn is_same_environment(a: &dyn SignIn, b: &dyn SignIn) -> bool {
    match (a.environment_id(), b.environment_id()) {
        (Some(a), Some(b)) => a == b,
        _ => a.base_url() == b.base_url(),
    }
}

fn day(sign_in: &dyn SignIn) -> String {
    sign_in.expires_at().format("%Y-%m-%d").to_string()
}

fn summary(credentials: &T3Credentials) -> Value {
    json!({
        "url": credentials.base_url,
        "environmentId": credentials.environment_id,
        "access": credentials.access,
        "expiresAt": credentials.expires_at,
        "expired": credentials.is_expired(),
    })
}

/// A failed sign-in; the hint to sign in again would be no help.
fn sign_in_failure(url: &str) -> impl Fn(Error) -> Failure {
    move |error| match error {
        Error::Auth(message) => Failure::new(format!("auth: {message}")),
        other => Failure::new(format!("cannot sign in at {url}: {other}")),
    }
}

impl Command {
    pub async fn run(self, context: &Context) -> Outcome {
        match self {
            Self::Login {
                url,
                pairing_code,
                access,
                name,
                client_name,
                output,
            } => {
                let options = PairOptions {
                    access,
                    client_name,
                    ..PairOptions::default()
                };
                let credentials = pair_with(&url, &pairing_code, options)
                    .await
                    .map_err(sign_in_failure(&url))?;
                let descriptor = fetch_descriptor(&credentials.base_url)
                    .await
                    .map_err(sign_in_failure(&url))?;
                let store = CredentialStore::shared()?;
                let alias =
                    Saved::load(&store)?.alias_for(name, &descriptor.label, &credentials, true);
                store.update(&alias, Some(&credentials))?;
                if output.json {
                    let mut result = json!({"alias": alias, "path": store.path()});
                    let Value::Object(summary) = summary(&credentials) else {
                        unreachable!("a JSON object")
                    };
                    result
                        .as_object_mut()
                        .expect("a JSON object")
                        .extend(summary);
                    say_json(&result);
                } else {
                    let T3Credentials {
                        base_url, access, ..
                    } = &credentials;
                    say!(
                        "Signed in to {alias} ({base_url}) as {access}, valid until {}.",
                        day(&credentials)
                    );
                }
            }
            Self::LoginNative {
                url,
                pairing_token,
                name,
                client_name,
                output,
            } => {
                let options = NativeSignInOptions {
                    label: client_name,
                    ..NativeSignInOptions::default()
                };
                let credentials = sign_in_native_with(&url, &pairing_token, options)
                    .await
                    .map_err(sign_in_failure(&url))?;
                let label = fetch_descriptor(&credentials.base_url)
                    .await
                    .map(|found| found.label)
                    .unwrap_or_default();
                let store = CredentialStore::shared()?;
                let alias = Saved::load(&store)?.alias_for(name, &label, &credentials, false);
                store.update_native(&alias, Some(&credentials))?;
                if output.json {
                    say_json(&json!({
                        "alias": alias,
                        "path": store.path(),
                        "url": credentials.base_url,
                        "scopes": credentials.scopes,
                        "expiresAt": credentials.expires_at,
                    }));
                } else {
                    let base_url = &credentials.base_url;
                    say!(
                        "Signed in natively to {alias} ({base_url}), valid until {}.",
                        day(&credentials)
                    );
                }
            }
            Self::Logout { alias } => logout(alias.as_deref().or(context.alias.as_deref())).await?,
            Self::Envs { output } => envs(output)?,
        }
        Ok(EXIT_OK)
    }
}

async fn logout(alias: Option<&str>) -> Result<(), Failure> {
    let store = CredentialStore::shared()?;
    let saved = Saved::load(&store)?;
    let entries = saved.by_alias();
    let (alias, _) = select(&entries, alias)?;
    store.update(alias, None)?;
    store.update_native(alias, None)?;
    let has_native = saved.native.contains_key(alias);
    let Some(credentials) = saved.mcp.get(alias) else {
        say!("Forgot {alias}. {NATIVE_TOKEN_STAYS}");
        return Ok(());
    };
    let environment = Some(credentials.environment_id.as_str());
    let revoked = revoke(
        &credentials.base_url,
        &credentials.access_token,
        environment,
    )
    .await
    .unwrap_or(false);
    match (revoked, has_native) {
        (true, true) => say!("Revoked the MCP token and forgot {alias}. {NATIVE_TOKEN_STAYS}"),
        (true, false) => say!("Revoked and forgot {alias}."),
        (false, true) => say!("Forgot {alias}. Its tokens stay valid until revoked in T3 Code."),
        (false, false) => say!("Forgot {alias}. The token stays valid until revoked in T3 Code."),
    }
    Ok(())
}

fn envs(output: Output) -> Result<(), Failure> {
    let saved = Saved::load(&CredentialStore::shared()?)?;
    let entries = saved.by_alias();
    if output.json {
        let mut listed = serde_json::Map::new();
        for (alias, entry) in entries {
            let mut item = saved
                .mcp
                .get(&alias)
                .map_or_else(|| json!({"url": entry.base_url()}), summary);
            if let Some(native) = saved.native.get(&alias) {
                item["native"] =
                    json!({"expiresAt": native.expires_at, "expired": native.is_expired()});
            }
            listed.insert(alias, item);
        }
        say_json(&listed);
        return Ok(());
    }
    if entries.is_empty() {
        say!("No environment saved. Run `pyt3 login <url> <pairing-code>`.");
    }
    for (alias, entry) in entries {
        let state = if entry.is_expired() {
            "EXPIRED".to_owned()
        } else {
            format!("until {}", day(entry))
        };
        let mcp = saved.mcp.get(&alias);
        let access = mcp.map_or("-", |credentials| credentials.access.as_str());
        let environment = mcp.map_or("-", |credentials| &credentials.environment_id);
        let native = if saved.native.contains_key(&alias) {
            "native"
        } else {
            "-"
        };
        say!(
            "{alias}\t{}\t{access}\t{state}\t{environment}\t{native}",
            entry.base_url()
        );
    }
    Ok(())
}
