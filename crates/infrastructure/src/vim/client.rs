//! Authenticated VIM session: login on first use, reuse, transparent re-login when it expires.

use std::{collections::HashMap, sync::Arc, time::Duration};

use reqwest::header::{CONTENT_TYPE, HeaderValue};
use secrecy::{ExposeSecret, SecretString};
use tokio::sync::{Mutex, OnceCell};
use tracing::{debug, warn};

use super::{error::VimError, objects::ObjectSet, requests, soap, xml::Node};

/// Subset of `ServiceContent` the exporter uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceContent {
    pub root_folder: String,
    pub property_collector: String,
    pub view_manager: String,
    pub session_manager: String,
    pub perf_manager: String,
    pub custom_fields_manager: String,
    pub api_version: String,
    pub full_name: String,
}

impl ServiceContent {
    fn parse(response: &Node) -> Result<Self, VimError> {
        let rv = response
            .child("returnval")
            .ok_or_else(|| VimError::Protocol("ServiceContent missing".to_owned()))?;
        let field = |name: &str| {
            rv.child_text(name)
                .map(str::to_owned)
                .ok_or_else(|| VimError::Protocol(format!("ServiceContent.{name} missing")))
        };
        Ok(Self {
            root_folder: field("rootFolder")?,
            property_collector: field("propertyCollector")?,
            view_manager: field("viewManager")?,
            session_manager: field("sessionManager")?,
            perf_manager: field("perfManager")?,
            custom_fields_manager: field("customFieldsManager")?,
            api_version: rv
                .path(&["about", "apiVersion"])
                .map(|n| n.trimmed().to_owned())
                .unwrap_or_default(),
            full_name: rv
                .path(&["about", "fullName"])
                .map(|n| n.trimmed().to_owned())
                .unwrap_or_default(),
        })
    }
}

pub struct Credentials {
    pub user: String,
    pub password: SecretString,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .finish()
    }
}

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `host`, `host:port` or a full `https://host[:port]` URL.
    pub target: String,
    pub ignore_ssl: bool,
    pub request_timeout: Duration,
}

/// Normalizes a target into the SDK endpoint URL.
pub fn sdk_url(target: &str) -> String {
    let base = if target.contains("://") {
        target.trim_end_matches('/').to_owned()
    } else {
        format!("https://{target}")
    };
    format!("{base}/sdk")
}

pub struct VimClient {
    http: reqwest::Client,
    endpoint: String,
    creds: Credentials,
    session: Mutex<Option<Arc<ServiceContent>>>,
    counters: OnceCell<Arc<HashMap<String, i32>>>,
}

impl std::fmt::Debug for VimClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VimClient")
            .field("endpoint", &self.endpoint)
            .field("user", &self.creds.user)
            .finish_non_exhaustive()
    }
}

const SOAP_ACTION: &str = "urn:vim25/6.5";

impl VimClient {
    pub fn new(config: &ClientConfig, creds: Credentials) -> Result<Self, VimError> {
        let http = reqwest::Client::builder()
            .cookie_store(true)
            .danger_accept_invalid_certs(config.ignore_ssl)
            .timeout(config.request_timeout)
            .user_agent(concat!("vmware_exporter/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(VimError::from_reqwest)?;
        Ok(Self {
            http,
            endpoint: sdk_url(&config.target),
            creds,
            session: Mutex::new(None),
            counters: OnceCell::new(),
        })
    }

    async fn post(&self, body: &str) -> Result<Node, VimError> {
        let started = std::time::Instant::now();
        let response = self
            .http
            .post(&self.endpoint)
            .header(
                CONTENT_TYPE,
                HeaderValue::from_static("text/xml; charset=utf-8"),
            )
            .header("SOAPAction", SOAP_ACTION)
            .body(soap::envelope(body))
            .send()
            .await
            .map_err(VimError::from_reqwest)?;
        let status = response.status();
        let text = response.text().await.map_err(VimError::from_reqwest)?;
        debug!(
            status = status.as_u16(),
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "soap call"
        );
        match soap::parse_response(&text) {
            Err(VimError::Xml(_) | VimError::Protocol(_)) if !status.is_success() => {
                Err(VimError::Http(format!("HTTP {status}")))
            }
            other => other,
        }
    }

    /// Returns the cached session, logging in first if there is none.
    async fn session(&self) -> Result<Arc<ServiceContent>, VimError> {
        let mut guard = self.session.lock().await;
        if let Some(content) = guard.as_ref() {
            return Ok(Arc::clone(content));
        }
        let content =
            ServiceContent::parse(&self.post(&requests::retrieve_service_content()).await?)?;
        self.post(&requests::login(
            &content.session_manager,
            &self.creds.user,
            self.creds.password.expose_secret(),
        ))
        .await?;
        debug!(version = %content.api_version, "vSphere session established");
        let content = Arc::new(content);
        *guard = Some(Arc::clone(&content));
        Ok(content)
    }

    /// Drops the session if it is still the one that failed.
    async fn invalidate(&self, stale: &Arc<ServiceContent>) {
        let mut guard = self.session.lock().await;
        if guard.as_ref().is_some_and(|c| Arc::ptr_eq(c, stale)) {
            *guard = None;
        }
    }

    /// Runs `op` with a live session; if the session expired, logs in again and retries once.
    pub async fn with_session<T, F, Fut>(&self, op: F) -> Result<T, VimError>
    where
        F: Fn(Arc<ServiceContent>) -> Fut,
        Fut: std::future::Future<Output = Result<T, VimError>>,
    {
        for attempt in 0..2 {
            let content = self.session().await?;
            match op(Arc::clone(&content)).await {
                Err(e) if e.is_not_authenticated() && attempt == 0 => {
                    warn!("vSphere session expired, logging in again");
                    self.invalidate(&content).await;
                }
                other => return other,
            }
        }
        Err(VimError::Protocol(
            "session could not be re-established".to_owned(),
        ))
    }

    /// One request/response; a stale session is renewed transparently.
    pub async fn call(&self, build: impl Fn(&ServiceContent) -> String) -> Result<Node, VimError> {
        self.with_session(|c| {
            let body = build(&c);
            async move { self.post(&body).await }
        })
        .await
    }

    /// Retrieves the given property specs for every object of the given types, following paging.
    pub async fn retrieve_view(
        &self,
        types: &[&str],
        specs: &[(&str, &[&str])],
        page_size: u32,
    ) -> Result<ObjectSet, VimError> {
        self.with_session(|c| async move {
            let view_response = self
                .post(&requests::create_container_view(
                    &c.view_manager,
                    &c.root_folder,
                    types,
                ))
                .await?;
            let view = view_response
                .child_text("returnval")
                .ok_or_else(|| {
                    VimError::Protocol("CreateContainerView returned no view".to_owned())
                })?
                .to_owned();
            let result = self
                .drain(
                    &c,
                    &requests::retrieve_view(&c.property_collector, &view, specs, page_size),
                )
                .await;
            if let Err(e) = self.post(&requests::destroy_view(&view)).await {
                debug!(error = %e, "DestroyView failed");
            }
            result
        })
        .await
    }

    /// Retrieves properties of explicitly named objects.
    pub async fn retrieve_objects(
        &self,
        kind: &str,
        ids: &[&str],
        paths: &[&str],
    ) -> Result<ObjectSet, VimError> {
        self.with_session(|c| async move {
            self.drain(
                &c,
                &requests::retrieve_objects(&c.property_collector, kind, ids, paths),
            )
            .await
        })
        .await
    }

    async fn drain(&self, c: &ServiceContent, first: &str) -> Result<ObjectSet, VimError> {
        let mut set = ObjectSet::default();
        let mut token = set.absorb(&self.post(first).await?);
        while let Some(t) = token {
            token = set.absorb(
                &self
                    .post(&requests::continue_retrieve(&c.property_collector, &t))
                    .await?,
            );
        }
        Ok(set)
    }

    /// `group.name.rollup` to counter id, loaded once per client.
    pub async fn perf_counters(&self) -> Result<Arc<HashMap<String, i32>>, VimError> {
        self.counters
            .get_or_try_init(|| async {
                let content = self.session().await?;
                let set = self
                    .retrieve_objects(
                        "PerformanceManager",
                        &[content.perf_manager.as_str()],
                        &["perfCounter"],
                    )
                    .await?;
                let map = set
                    .iter()
                    .flat_map(|(_, o)| o.items("perfCounter"))
                    .filter_map(|c| {
                        let group = c.path(&["groupInfo", "key"])?.trimmed();
                        let name = c.path(&["nameInfo", "key"])?.trimmed();
                        let rollup = c.child_text("rollupType")?;
                        let key = c.child_text("key")?.parse().ok()?;
                        Some((format!("{group}.{name}.{rollup}"), key))
                    })
                    .collect();
                Ok(Arc::new(map))
            })
            .await
            .map(Arc::clone)
    }

    /// Ends the session; failures are ignored because the process is shutting down.
    pub async fn logout(&self) {
        let session = self.session.lock().await.take();
        if let Some(c) = session {
            let _ = self.post(&requests::logout(&c.session_manager)).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{body_string_contains, method, path},
    };

    use super::*;

    const SERVICE_CONTENT: &str = include_str!("../../tests/fixtures/service_content.xml");
    const LOGIN: &str = include_str!("../../tests/fixtures/login.xml");
    const FAULT: &str = include_str!("../../tests/fixtures/fault_unauth.xml");

    fn client(server: &MockServer) -> VimClient {
        VimClient::new(
            &ClientConfig {
                target: server.uri(),
                ignore_ssl: true,
                request_timeout: Duration::from_secs(5),
            },
            Credentials {
                user: "u&ser".into(),
                password: SecretString::from("p<w".to_owned()),
            },
        )
        .unwrap()
    }

    fn xml(body: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_string(body)
    }

    async fn mount_session(server: &MockServer) {
        Mock::given(method("POST"))
            .and(path("/sdk"))
            .and(body_string_contains("<RetrieveServiceContent"))
            .respond_with(xml(SERVICE_CONTENT))
            .mount(server)
            .await;
        Mock::given(method("POST"))
            .and(path("/sdk"))
            .and(body_string_contains("<Login "))
            .and(body_string_contains("<userName>u&amp;ser</userName>"))
            .and(body_string_contains("<password>p&lt;w</password>"))
            .respond_with(xml(LOGIN))
            .mount(server)
            .await;
    }

    fn count(server_requests: &[wiremock::Request], needle: &str) -> usize {
        server_requests
            .iter()
            .filter(|r| String::from_utf8_lossy(&r.body).contains(needle))
            .count()
    }

    #[test]
    fn builds_sdk_urls() {
        assert_eq!(sdk_url("vc.example.com"), "https://vc.example.com/sdk");
        assert_eq!(sdk_url("vc:8989"), "https://vc:8989/sdk");
        assert_eq!(sdk_url("http://127.0.0.1:1/"), "http://127.0.0.1:1/sdk");
    }

    #[test]
    fn credentials_debug_hides_password() {
        let c = Credentials {
            user: "root".into(),
            password: SecretString::from("hunter2".to_owned()),
        };
        let shown = format!("{c:?}");
        assert!(shown.contains("root") && !shown.contains("hunter2"));
    }

    #[tokio::test]
    async fn logs_in_once_and_reuses_the_session() {
        let server = MockServer::start().await;
        mount_session(&server).await;
        Mock::given(method("POST"))
            .and(body_string_contains("<CreateContainerView"))
            .respond_with(xml(include_str!("../../tests/fixtures/create_view.xml")))
            .mount(&server)
            .await;
        let c = client(&server);
        for _ in 0..3 {
            c.call(|s| {
                requests::create_container_view(&s.view_manager, &s.root_folder, &["Folder"])
            })
            .await
            .unwrap();
        }
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(count(&reqs, "<Login "), 1);
        assert_eq!(count(&reqs, "<RetrieveServiceContent"), 1);
        assert_eq!(count(&reqs, "<CreateContainerView"), 3);
        assert!(!format!("{c:?}").contains("p<w"));
    }

    #[tokio::test]
    async fn logs_in_again_when_the_session_expired() {
        let server = MockServer::start().await;
        mount_session(&server).await;
        Mock::given(method("POST"))
            .and(body_string_contains("<CreateContainerView"))
            .respond_with(ResponseTemplate::new(500).set_body_string(FAULT))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<CreateContainerView"))
            .respond_with(xml(include_str!("../../tests/fixtures/create_view.xml")))
            .with_priority(2)
            .mount(&server)
            .await;
        let c = client(&server);
        let r = c
            .call(|s| requests::create_container_view(&s.view_manager, &s.root_folder, &["Folder"]))
            .await
            .unwrap();
        assert_eq!(r.name, "CreateContainerViewResponse");
        assert_eq!(
            count(&server.received_requests().await.unwrap(), "<Login "),
            2
        );
    }

    #[tokio::test]
    async fn gives_up_when_login_keeps_failing() {
        let server = MockServer::start().await;
        mount_session(&server).await;
        Mock::given(method("POST"))
            .and(body_string_contains("<CreateContainerView"))
            .respond_with(ResponseTemplate::new(500).set_body_string(FAULT))
            .mount(&server)
            .await;
        let err = client(&server)
            .call(|s| requests::create_container_view(&s.view_manager, &s.root_folder, &["Folder"]))
            .await
            .unwrap_err();
        assert!(err.is_not_authenticated(), "{err}");
    }

    #[tokio::test]
    async fn maps_non_soap_http_errors_without_leaking_urls() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(503).set_body_string("busy"))
            .mount(&server)
            .await;
        let err = client(&server).call(|_| String::new()).await.unwrap_err();
        assert!(
            matches!(&err, VimError::Http(m) if m.contains("503")),
            "{err}"
        );
    }

    #[tokio::test]
    async fn reports_connection_failures_and_timeouts_as_transport_errors() {
        let refused = VimClient::new(
            &ClientConfig {
                target: "http://127.0.0.1:1".into(),
                ignore_ssl: true,
                request_timeout: Duration::from_secs(2),
            },
            Credentials {
                user: "u".into(),
                password: SecretString::from("p".to_owned()),
            },
        )
        .unwrap();
        let err = refused.call(|_| String::new()).await.unwrap_err();
        assert!(
            matches!(&err, VimError::Http(m) if !m.contains("127.0.0.1")),
            "{err}"
        );

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(xml(SERVICE_CONTENT).set_delay(Duration::from_millis(500)))
            .mount(&server)
            .await;
        let slow = VimClient::new(
            &ClientConfig {
                target: server.uri(),
                ignore_ssl: true,
                request_timeout: Duration::from_millis(50),
            },
            Credentials {
                user: "u".into(),
                password: SecretString::from("p".to_owned()),
            },
        )
        .unwrap();
        assert!(matches!(
            slow.call(|_| String::new()).await.unwrap_err(),
            VimError::Timeout
        ));
    }

    #[tokio::test]
    async fn retrieve_view_follows_paging_and_destroys_the_view() {
        let server = MockServer::start().await;
        mount_session(&server).await;
        Mock::given(method("POST"))
            .and(body_string_contains("<CreateContainerView"))
            .respond_with(xml(include_str!("../../tests/fixtures/create_view.xml")))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<RetrievePropertiesEx"))
            .respond_with(xml(include_str!("../../tests/fixtures/vms_page1.xml")))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<ContinueRetrievePropertiesEx"))
            .respond_with(xml(include_str!("../../tests/fixtures/vms_page2.xml")))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<ContinueRetrievePropertiesEx"))
            .respond_with(xml(
                r#"<e:Envelope xmlns:e="x"><e:Body><R xmlns="urn:vim25"/></e:Body></e:Envelope>"#,
            ))
            .with_priority(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(body_string_contains("<DestroyView"))
            .respond_with(xml(
                r#"<e:Envelope xmlns:e="x"><e:Body><DestroyViewResponse/></e:Body></e:Envelope>"#,
            ))
            .mount(&server)
            .await;
        let set = client(&server)
            .retrieve_view(&["VirtualMachine"], &[("VirtualMachine", &["name"])], 2)
            .await
            .unwrap();
        assert_eq!(set.len(), 4);
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(count(&reqs, "<ContinueRetrievePropertiesEx"), 2);
        assert_eq!(count(&reqs, "<DestroyView"), 1);
    }

    #[tokio::test]
    async fn loads_perf_counters_once() {
        let server = MockServer::start().await;
        mount_session(&server).await;
        Mock::given(method("POST"))
            .and(body_string_contains("perfCounter"))
            .respond_with(xml(include_str!("../../tests/fixtures/perf_counters.xml")))
            .mount(&server)
            .await;
        let c = client(&server);
        let a = c.perf_counters().await.unwrap();
        let b = c.perf_counters().await.unwrap();
        assert_eq!(a.get("cpu.usagemhz.average"), Some(&6));
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(
            count(&server.received_requests().await.unwrap(), "perfCounter"),
            1
        );
    }

    #[tokio::test]
    async fn logout_ends_the_session_and_is_idempotent() {
        let server = MockServer::start().await;
        mount_session(&server).await;
        Mock::given(method("POST"))
            .and(body_string_contains("<Logout"))
            .respond_with(xml(include_str!("../../tests/fixtures/logout.xml")))
            .mount(&server)
            .await;
        let c = client(&server);
        c.logout().await;
        assert_eq!(
            count(&server.received_requests().await.unwrap(), "<Logout"),
            0,
            "no session, nothing to end"
        );
        c.session().await.unwrap();
        c.logout().await;
        c.logout().await;
        assert_eq!(
            count(&server.received_requests().await.unwrap(), "<Logout"),
            1
        );
    }

    #[test]
    fn service_content_requires_core_fields() {
        let bad = Node::parse("<R><returnval><rootFolder>g</rootFolder></returnval></R>").unwrap();
        assert!(matches!(
            ServiceContent::parse(&bad),
            Err(VimError::Protocol(_))
        ));
        assert!(matches!(
            ServiceContent::parse(&Node::parse("<R/>").unwrap()),
            Err(VimError::Protocol(_))
        ));
        let ok = soap::parse_response(SERVICE_CONTENT).unwrap();
        let sc = ServiceContent::parse(&ok).unwrap();
        assert_eq!(
            (sc.root_folder.as_str(), sc.api_version.as_str()),
            ("group-d1", "6.5")
        );
        assert!(sc.full_name.contains("govmomi"));
    }
}
