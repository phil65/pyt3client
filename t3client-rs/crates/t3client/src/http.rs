//! What the HTTP parts of the client share.

use std::time::Duration;

use reqwest::header::HeaderValue;
use reqwest::{Client, Response, StatusCode};
use secrecy::{ExposeSecret, SecretString};

use crate::error::{Error, Result};

/// Default timeout of a sign-in request.
pub(crate) const AUTH_TIMEOUT: Duration = Duration::from_secs(30);

/// Longest a TCP and TLS handshake may take, whatever the timeout of the request.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(60);

/// A client with this crate's defaults.
///
/// It has no timeout of its own: each request sets one, except for the WebSocket.
pub(crate) fn client() -> Result<Client> {
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .build()
        .map_err(|error| Error::Connection {
            message: format!("HTTP client: {error}"),
            source: Some(Box::new(error)),
        })
}

/// `base_url` as the origin all endpoints hang off: without a trailing `/` or `/mcp` (as shown by
/// "Copy MCP URL"), the scheme in lower case.
pub(crate) fn origin(base_url: &str) -> String {
    let url = base_url.trim_end_matches('/');
    let url = url.strip_suffix("/mcp").unwrap_or(url);
    match url.split_once("://") {
        Some((scheme, rest)) => format!("{}://{rest}", scheme.to_ascii_lowercase()),
        None => url.to_owned(),
    }
}

/// An `authorization` header that HTTP libraries leave out of their logs.
pub(crate) fn bearer(token: &SecretString) -> Result<HeaderValue> {
    let mut value =
        HeaderValue::from_str(&format!("Bearer {}", token.expose_secret())).map_err(|_| {
            Error::Auth("the token has characters that no HTTP header can carry".into())
        })?;
    value.set_sensitive(true);
    Ok(value)
}

/// A response read to its end.
pub(crate) struct Answer {
    pub status: StatusCode,
    pub url: String,
    pub body: Vec<u8>,
}

impl Answer {
    pub async fn read(response: Response, what: &str) -> Result<Self> {
        let status = response.status();
        let url = response.url().to_string();
        match response.bytes().await {
            Ok(body) => Ok(Self {
                status,
                url,
                body: body.into(),
            }),
            Err(error) => Err(Error::request(what, &url, error)),
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn unexpected(&self, message: impl Into<String>) -> Error {
        Error::Http {
            message: message.into(),
            status: self.status.as_u16(),
            body: self.text(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_drops_the_mcp_path_and_lowers_the_scheme() {
        assert_eq!(origin("HTTP://T3.test/mcp"), "http://T3.test");
        assert_eq!(origin("https://t3.test:3773/"), "https://t3.test:3773");
        assert_eq!(origin("http://t3.test/base/mcp/"), "http://t3.test/base");
    }

    #[test]
    fn bearer_is_sensitive() {
        let header = bearer(&SecretString::from("secret-token")).unwrap();
        assert!(!format!("{header:?}").contains("secret-token"));
        assert!(bearer(&SecretString::from("a\nb")).is_err());
    }
}
