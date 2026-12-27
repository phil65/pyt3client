//! Saved sign-ins, one per environment alias (written by `t3c login`).
//!
//! The file is `$XDG_CONFIG_HOME/pyt3client/credentials.json` (falling back to
//! `~/.config/pyt3client/credentials.json`), readable by the owner only. It is the file of
//! [pyt3client](https://github.com/phil65/pyt3client), in the same format and under the same lock:
//! both tools see each other's sign-ins. Next to the MCP sign-ins (`environments`) it keeps native
//! ones (`native`, written by `t3c login-native`) under the same aliases.
//!
//! It holds bearer tokens: anyone who can read it can act on those environments at the approved
//! access level until the token expires (30 days) or is revoked in T3 Code under Settings ->
//! Sharing & access.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{Error, Result};
use crate::models::auth::{T3Credentials, T3NativeCredentials};

const STORE_VERSION: i64 = 1;

/// An alias from the environment's label, else its host: lower case, no spaces.
#[must_use]
pub fn default_alias(label: &str, base_url: &str) -> String {
    let mut alias = String::new();
    let mut in_gap = false;
    for c in label.trim().to_lowercase().chars() {
        let keep = c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-');
        if keep {
            alias.push(c);
        } else if !in_gap {
            alias.push('-');
        }
        in_gap = !keep;
    }
    let alias = alias.trim_matches('-');
    if !alias.is_empty() {
        return alias.to_owned();
    }
    let host = url::Url::parse(base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned));
    host.unwrap_or_else(|| "t3".to_owned())
}

/// The saved sign-in named `alias`, or the only one when `alias` is `None`.
///
/// # Errors
///
/// [`Error::Store`] when nothing is saved, the alias is unknown, or several are saved and none was
/// chosen.
pub fn select<'a, C>(
    saved: &'a BTreeMap<String, C>,
    alias: Option<&str>,
) -> Result<(&'a str, &'a C)> {
    let names = || {
        saved
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut entries = saved.iter();
    let first = entries.next().ok_or_else(|| {
        Error::Store("No environment saved. Run `t3c login <url> <pairing-code>` first.".to_owned())
    })?;
    let chosen = match alias {
        Some(alias) => saved.get_key_value(alias).ok_or_else(|| {
            Error::Store(format!(
                "No saved environment '{alias}'. Saved: {}",
                names()
            ))
        })?,
        None if entries.next().is_none() => first,
        None => {
            return Err(Error::Store(format!(
                "Several environments are saved; choose one with --env or T3C_ENV: {}",
                names()
            )));
        }
    };
    Ok((chosen.0.as_str(), chosen.1))
}

/// The file as it is; entries stay raw, so that fields another version adds survive a rewrite.
#[derive(Serialize, Deserialize)]
struct StoreFile {
    version: i64,
    environments: Map<String, Value>,
    /// Native sign-ins by alias; absent from files written before they existed.
    #[serde(default)]
    native: Map<String, Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Clone, Copy)]
enum Table {
    Mcp,
    Native,
}

impl StoreFile {
    fn table(&mut self, table: Table) -> &mut Map<String, Value> {
        match table {
            Table::Mcp => &mut self.environments,
            Table::Native => &mut self.native,
        }
    }
}

/// The file of saved sign-ins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialStore {
    path: PathBuf,
}

impl CredentialStore {
    /// The file shared with pyt3client: `$XDG_CONFIG_HOME/pyt3client/credentials.json`, or below
    /// `~/.config`.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when there is neither `XDG_CONFIG_HOME` nor a home directory.
    pub fn shared() -> Result<Self> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|directory| !directory.is_empty())
            .map(PathBuf::from)
            .or_else(|| Some(std::env::home_dir()?.join(".config")))
            .ok_or_else(|| {
                Error::Store("no home directory to keep the credentials in".to_owned())
            })?;
        Ok(Self::at(config.join("pyt3client").join("credentials.json")))
    }

    /// A store in another file.
    #[must_use]
    pub fn at(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn error(&self, what: &str, error: impl std::fmt::Display) -> Error {
        Error::Store(format!("{} {what}: {error}", self.path.display()))
    }

    fn read(&self) -> Result<StoreFile> {
        match fs::read(&self.path) {
            Ok(content) => serde_json::from_slice(&content).map_err(|error| {
                self.error("is not a valid credentials file", without_value(&error))
            }),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(StoreFile {
                version: STORE_VERSION,
                environments: Map::new(),
                native: Map::new(),
                extra: Map::new(),
            }),
            Err(error) => Err(self.error("cannot be read", error)),
        }
    }

    fn entries<C: DeserializeOwned>(&self, table: Table) -> Result<BTreeMap<String, C>> {
        let mut stored = self.read()?;
        std::mem::take(stored.table(table))
            .into_iter()
            .map(|(alias, entry)| match serde_json::from_value(entry) {
                Ok(credentials) => Ok((alias, credentials)),
                Err(error) => Err(self.error(
                    &format!("holds an invalid sign-in for '{alias}'"),
                    without_value(&error),
                )),
            })
            .collect()
    }

    /// All saved MCP sign-ins by alias; empty when nothing is saved yet.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when the file cannot be read.
    pub fn load(&self) -> Result<BTreeMap<String, T3Credentials>> {
        self.entries(Table::Mcp)
    }

    /// All saved native sign-ins by alias.
    ///
    /// # Errors
    ///
    /// As [`load`](Self::load).
    pub fn load_native(&self) -> Result<BTreeMap<String, T3NativeCredentials>> {
        self.entries(Table::Native)
    }

    /// Replace the saved MCP sign-ins (native ones stay); the file has mode 0600.
    ///
    /// To add or remove one sign-in, use [`update`](Self::update): it doesn't lose concurrent ones.
    ///
    /// # Errors
    ///
    /// [`Error::Store`] when the file cannot be read or written.
    pub fn save(&self, environments: &BTreeMap<String, T3Credentials>) -> Result<()> {
        self.modify(Table::Mcp, |table| {
            *table = environments
                .iter()
                .map(|(alias, entry)| (alias.clone(), entry_of(entry)))
                .collect();
        })
    }

    /// Replace the saved native sign-ins (MCP ones stay); see
    /// [`update_native`](Self::update_native).
    ///
    /// # Errors
    ///
    /// As [`save`](Self::save).
    pub fn save_native(&self, native: &BTreeMap<String, T3NativeCredentials>) -> Result<()> {
        self.modify(Table::Native, |table| {
            *table = native
                .iter()
                .map(|(alias, entry)| (alias.clone(), entry_of(entry)))
                .collect();
        })
    }

    /// Save (or with `None`, forget) the MCP sign-in of one alias; the others stay.
    ///
    /// # Errors
    ///
    /// As [`save`](Self::save).
    pub fn update(&self, alias: &str, credentials: Option<&T3Credentials>) -> Result<()> {
        self.modify(Table::Mcp, |table| set(table, alias, credentials))
    }

    /// Save (or with `None`, forget) the native sign-in of one alias; the others stay.
    ///
    /// # Errors
    ///
    /// As [`save`](Self::save).
    pub fn update_native(
        &self,
        alias: &str,
        credentials: Option<&T3NativeCredentials>,
    ) -> Result<()> {
        self.modify(Table::Native, |table| set(table, alias, credentials))
    }

    fn modify(&self, table: Table, change: impl FnOnce(&mut Map<String, Value>)) -> Result<()> {
        let _lock = self
            .lock()
            .map_err(|error| self.error("cannot be locked", error))?;
        let mut stored = self.read()?;
        stored.version = STORE_VERSION;
        change(stored.table(table));
        self.write(&stored)
            .map_err(|error| self.error("cannot be written", error))
    }

    fn directory(&self) -> std::io::Result<&Path> {
        let directory = self
            .path
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(directory)?;
        Ok(directory)
    }

    /// An exclusive lock on `credentials.json.lock` (across processes, pyt3client's included).
    ///
    /// Every read-modify-write holds it, so concurrent sign-ins don't overwrite each other.
    fn lock(&self) -> std::io::Result<File> {
        self.directory()?;
        let mut path = self.path.clone().into_os_string();
        path.push(".lock");
        let mut options = OpenOptions::new();
        options.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = options.open(path)?;
        file.lock()?;
        Ok(file)
    }

    fn write(&self, store: &StoreFile) -> std::io::Result<()> {
        // A temporary file per write (mode 0600); the rename replaces the store atomically.
        let mut file = tempfile::Builder::new()
            .prefix(".credentials.json.")
            .suffix(".tmp")
            .tempfile_in(self.directory()?)?;
        serde_json::to_writer_pretty(&mut file, store)?;
        file.write_all(b"\n")?;
        file.persist(&self.path)?;
        Ok(())
    }
}

fn entry_of(credentials: &impl Serialize) -> Value {
    serde_json::to_value(credentials).expect("credentials are plain data")
}

fn set(table: &mut Map<String, Value>, alias: &str, credentials: Option<&impl Serialize>) {
    match credentials {
        Some(credentials) => {
            table.insert(alias.to_owned(), entry_of(credentials));
            table.sort_keys();
        }
        None => {
            table.shift_remove(alias);
        }
    }
}

/// What is wrong, without the offending value: it may be a token.
fn without_value(error: &serde_json::Error) -> String {
    let message = error.to_string();
    match message.split_once(", expected ") {
        Some((_, expected)) => format!("expected {expected}"),
        None => message,
    }
}
