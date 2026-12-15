//! Errors of the SOAP client and their mapping onto the domain's repository errors.

use vmware_exporter_domain::error::RepositoryError;

use super::xml::XmlError;

#[derive(Debug, thiserror::Error)]
pub enum VimError {
    #[error("request failed: {0}")]
    Http(String),
    #[error("request timed out")]
    Timeout,
    #[error(transparent)]
    Xml(#[from] XmlError),
    #[error("SOAP fault {kind}: {message}")]
    Fault { kind: String, message: String },
    #[error("unexpected response: {0}")]
    Protocol(String),
}

impl VimError {
    pub fn is_not_authenticated(&self) -> bool {
        matches!(self, Self::Fault { kind, .. } if kind == "NotAuthenticated")
    }

    /// Converts a transport error without leaking URLs or credentials.
    pub fn from_reqwest(err: reqwest::Error) -> Self {
        if err.is_timeout() {
            Self::Timeout
        } else if err.is_connect() {
            Self::Http(format!("connection failed: {}", cause_chain(err)))
        } else {
            Self::Http(cause_chain(err))
        }
    }
}

/// Messages of a transport error and its causes, without the URL: the usual reason for a failed
/// connection (DNS lookup, refused, TLS handshake, certificate) is only in the innermost cause.
pub fn cause_chain(err: reqwest::Error) -> String {
    let err = err.without_url();
    let mut parts = vec![err.to_string()];
    let mut source = std::error::Error::source(&err);
    while let Some(cause) = source {
        let text = cause.to_string();
        if parts.last() != Some(&text) {
            parts.push(text);
        }
        source = cause.source();
    }
    parts.join(": ")
}

impl From<VimError> for RepositoryError {
    fn from(err: VimError) -> Self {
        match err {
            VimError::Timeout => Self::Timeout,
            VimError::Http(m) => Self::Unavailable(m),
            VimError::Fault { kind, message }
                if kind == "InvalidLogin" || kind == "NotAuthenticated" =>
            {
                Self::Auth(format!("{kind} {message}").trim().to_owned())
            }
            other => Self::Protocol(other.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fault(kind: &str) -> VimError {
        VimError::Fault {
            kind: kind.into(),
            message: String::new(),
        }
    }

    #[tokio::test]
    async fn connection_errors_name_their_cause_but_not_the_url() {
        let client = reqwest::Client::new();
        let refused = client
            .get("http://127.0.0.1:1/secret-path")
            .send()
            .await
            .unwrap_err();
        let msg = VimError::from_reqwest(refused).to_string();
        assert!(
            msg.contains("connection failed") && msg.to_lowercase().contains("refused"),
            "{msg}"
        );
        assert!(
            !msg.contains("127.0.0.1") && !msg.contains("secret-path"),
            "{msg}"
        );

        let dns = client
            .get("http://no-such-host.invalid/")
            .send()
            .await
            .unwrap_err();
        let msg = VimError::from_reqwest(dns).to_string();
        assert!(
            msg.to_lowercase().contains("dns") || msg.to_lowercase().contains("lookup"),
            "{msg}"
        );
        assert!(!msg.contains("no-such-host"), "{msg}");
    }

    #[test]
    fn detects_not_authenticated_only() {
        assert!(fault("NotAuthenticated").is_not_authenticated());
        assert!(!fault("InvalidLogin").is_not_authenticated());
        assert!(!VimError::Timeout.is_not_authenticated());
    }

    #[test]
    fn maps_to_repository_errors() {
        assert_eq!(
            RepositoryError::from(VimError::Timeout),
            RepositoryError::Timeout
        );
        assert!(matches!(
            RepositoryError::from(VimError::Http("x".into())),
            RepositoryError::Unavailable(_)
        ));
        assert!(matches!(
            RepositoryError::from(fault("InvalidLogin")),
            RepositoryError::Auth(_)
        ));
        assert!(matches!(
            RepositoryError::from(fault("NotAuthenticated")),
            RepositoryError::Auth(_)
        ));
        assert!(matches!(
            RepositoryError::from(fault("Other")),
            RepositoryError::Protocol(_)
        ));
        assert!(matches!(
            RepositoryError::from(VimError::Protocol("p".into())),
            RepositoryError::Protocol(_)
        ));
        let xml = super::super::xml::Node::parse("").unwrap_err();
        assert!(matches!(
            RepositoryError::from(VimError::from(xml)),
            RepositoryError::Protocol(_)
        ));
    }
}
