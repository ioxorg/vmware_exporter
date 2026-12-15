//! Tags over the vCenter REST API: the Automation API (`/api`, vSphere 7.0 U2+) when it exists,
//! otherwise the legacy `/rest/com/vmware/cis` API (vSphere 6.x and older 7.x).

use std::sync::Arc;

use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt, stream};
use reqwest::{Method, RequestBuilder, StatusCode};
use secrecy::{ExposeSecret, SecretString};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tracing::{debug, warn};
use vmware_exporter_domain::{
    error::RepositoryError,
    moref::MoRef,
    ports::TagRepository,
    tags::{TagIndex, TagTarget},
};

/// Concurrent tag-name lookups.
const NAME_CONCURRENCY: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Api {
    Modern,
    Legacy,
}

impl Api {
    fn session_path(self) -> &'static str {
        match self {
            Self::Modern => "/api/session",
            Self::Legacy => "/rest/com/vmware/cis/session",
        }
    }

    fn list_path(self) -> &'static str {
        match self {
            Self::Modern => "/api/cis/tagging/tag",
            Self::Legacy => "/rest/com/vmware/cis/tagging/tag",
        }
    }

    fn attached_path(self) -> &'static str {
        match self {
            Self::Modern => "/api/cis/tagging/tag-association?action=list-attached-objects-on-tags",
            Self::Legacy => {
                "/rest/com/vmware/cis/tagging/tag-association?~action=list-attached-objects-on-tags"
            }
        }
    }

    fn tag_path(self, id: &str) -> String {
        match self {
            Self::Modern => format!("/api/cis/tagging/tag/{id}"),
            Self::Legacy => format!("/rest/com/vmware/cis/tagging/tag/id:{id}"),
        }
    }

    /// Legacy responses wrap everything in `{"value": ...}`.
    fn unwrap(self, body: Value) -> Value {
        match (self, body) {
            (Self::Legacy, Value::Object(mut o)) => o.remove("value").unwrap_or(Value::Null),
            (_, other) => other,
        }
    }
}

#[derive(Debug, Clone)]
struct Session {
    api: Api,
    token: String,
}

pub struct RestTagClient {
    http: reqwest::Client,
    base: String,
    user: String,
    password: SecretString,
    session: Mutex<Option<Session>>,
}

impl std::fmt::Debug for RestTagClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestTagClient")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Deserialize)]
struct Attached {
    tag_id: String,
    #[serde(default)]
    object_ids: Vec<ObjectId>,
}

#[derive(Debug, Deserialize)]
struct ObjectId {
    id: String,
    #[serde(rename = "type")]
    kind: String,
}

fn unavailable(e: reqwest::Error) -> RepositoryError {
    if e.is_timeout() {
        RepositoryError::Timeout
    } else {
        RepositoryError::Unavailable(crate::vim::error::cause_chain(e))
    }
}

fn target_of(kind: &str) -> Option<TagTarget> {
    match kind {
        "VirtualMachine" => Some(TagTarget::Vm),
        "HostSystem" => Some(TagTarget::Host),
        "Datastore" => Some(TagTarget::Datastore),
        _ => None,
    }
}

impl RestTagClient {
    /// `http` must already carry the timeout and certificate policy; `base` is `https://host[:port]`.
    pub fn new(
        http: reqwest::Client,
        base: impl Into<String>,
        user: String,
        password: SecretString,
    ) -> Arc<Self> {
        Arc::new(Self {
            http,
            base: base.into().trim_end_matches('/').to_owned(),
            user,
            password,
            session: Mutex::new(None),
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    async fn login(&self) -> Result<Session, RepositoryError> {
        for api in [Api::Modern, Api::Legacy] {
            let response = self
                .http
                .post(self.url(api.session_path()))
                .basic_auth(&self.user, Some(self.password.expose_secret()))
                .send()
                .await
                .map_err(unavailable)?;
            match response.status() {
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED if api == Api::Modern => {
                    debug!("Automation API not available, using legacy tagging API");
                    continue;
                }
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    return Err(RepositoryError::Auth(
                        "tagging API rejected the credentials".to_owned(),
                    ));
                }
                s if !s.is_success() => {
                    return Err(RepositoryError::Unavailable(format!(
                        "tagging session: HTTP {s}"
                    )));
                }
                _ => {}
            }
            let body: Value = response
                .json()
                .await
                .map_err(|e| RepositoryError::Protocol(e.without_url().to_string()))?;
            let Value::String(token) = api.unwrap(body) else {
                return Err(RepositoryError::Protocol(
                    "tagging session token missing".to_owned(),
                ));
            };
            return Ok(Session { api, token });
        }
        Err(RepositoryError::Unavailable(
            "no tagging API available".to_owned(),
        ))
    }

    async fn session(&self) -> Result<Session, RepositoryError> {
        let mut guard = self.session.lock().await;
        if let Some(s) = guard.as_ref() {
            return Ok(s.clone());
        }
        let s = self.login().await?;
        *guard = Some(s.clone());
        Ok(s)
    }

    async fn send(
        &self,
        session: &Session,
        build: impl Fn(&reqwest::Client) -> RequestBuilder,
    ) -> Result<Value, RepositoryError> {
        let response = build(&self.http)
            .header("vmware-api-session-id", &session.token)
            .send()
            .await
            .map_err(unavailable)?;
        match response.status() {
            StatusCode::UNAUTHORIZED => {
                *self.session.lock().await = None;
                Err(RepositoryError::Auth("tagging session expired".to_owned()))
            }
            s if !s.is_success() => Err(RepositoryError::Unavailable(format!(
                "tagging API: HTTP {s}"
            ))),
            _ => {
                let body: Value = response
                    .json()
                    .await
                    .map_err(|e| RepositoryError::Protocol(e.without_url().to_string()))?;
                Ok(session.api.unwrap(body))
            }
        }
    }

    async fn fetch(&self, session: &Session) -> Result<TagIndex, RepositoryError> {
        let api = session.api;
        let ids: Vec<String> = match self
            .send(session, |h| {
                h.request(Method::GET, self.url(api.list_path()))
            })
            .await?
        {
            Value::Array(items) => items
                .into_iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        };
        if ids.is_empty() {
            return Ok(TagIndex::default());
        }
        let attached: Vec<Attached> = {
            let body = json!({ "tag_ids": ids });
            let value = self
                .send(session, |h| {
                    h.post(self.url(api.attached_path())).json(&body)
                })
                .await?;
            serde_json::from_value(value).map_err(|e| RepositoryError::Protocol(e.to_string()))?
        };
        let wanted: Vec<String> = attached
            .iter()
            .filter(|a| !a.object_ids.is_empty())
            .map(|a| a.tag_id.clone())
            .collect();
        let names: std::collections::HashMap<String, String> = stream::iter(wanted)
            .map(|id| async move {
                let v = self
                    .send(session, |h| h.get(self.url(&api.tag_path(&id))))
                    .await?;
                Ok::<_, RepositoryError>(
                    v.get("name")
                        .and_then(Value::as_str)
                        .map(|n| (id.clone(), n.to_owned())),
                )
            })
            .buffer_unordered(NAME_CONCURRENCY)
            .try_filter_map(|x| async move { Ok(x) })
            .try_collect()
            .await?;
        let mut index = TagIndex::default();
        for a in attached {
            let Some(name) = names.get(&a.tag_id) else {
                continue;
            };
            for o in a.object_ids {
                if let Some(target) = target_of(&o.kind) {
                    index.insert(target, MoRef::new(o.id), name.clone());
                }
            }
        }
        Ok(index)
    }
}

#[async_trait]
impl TagRepository for RestTagClient {
    async fn tags(&self) -> Result<TagIndex, RepositoryError> {
        let session = self.session().await?;
        match self.fetch(&session).await {
            Err(RepositoryError::Auth(_)) => {
                warn!("tagging session expired, logging in again");
                let session = self.session().await?;
                self.fetch(&session).await
            }
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path, query_param_is_missing},
    };

    use super::*;

    const LEGACY_LIST: &str = include_str!("../tests/fixtures/tags_legacy_list.json");
    const LEGACY_ATTACHED: &str = include_str!("../tests/fixtures/tags_legacy_attached.json");
    const GOLD: &str = "urn:vmomi:InventoryServiceTag:ff351728-a17f-4616-95bd-ea03ff5987ce:GLOBAL";
    const SILVER: &str =
        "urn:vmomi:InventoryServiceTag:7e59718b-99c5-40be-8996-bddee318105f:GLOBAL";

    fn client(server: &MockServer) -> Arc<RestTagClient> {
        RestTagClient::new(
            reqwest::Client::new(),
            server.uri(),
            "u".into(),
            SecretString::from("p".to_owned()),
        )
    }

    fn json_body(v: &str) -> ResponseTemplate {
        ResponseTemplate::new(200)
            .insert_header("content-type", "application/json")
            .set_body_string(v.to_owned())
    }

    async fn legacy_server() -> MockServer {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/session"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/com/vmware/cis/session"))
            .respond_with(json_body(r#"{"value":"tok-1"}"#))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/com/vmware/cis/tagging/tag"))
            .and(header("vmware-api-session-id", "tok-1"))
            .respond_with(json_body(LEGACY_LIST))
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/com/vmware/cis/tagging/tag-association"))
            .respond_with(json_body(LEGACY_ATTACHED))
            .mount(&s)
            .await;
        for (id, name) in [(GOLD, "gold"), (SILVER, "silver")] {
            Mock::given(method("GET"))
                .and(path(format!("/rest/com/vmware/cis/tagging/tag/id:{id}")))
                .respond_with(json_body(&format!(
                    r#"{{"value":{{"id":"{id}","name":"{name}"}}}}"#
                )))
                .mount(&s)
                .await;
        }
        s
    }

    #[tokio::test]
    async fn reads_tags_over_the_legacy_api_recorded_from_vcsim() {
        let server = legacy_server().await;
        let index = client(&server).tags().await.unwrap();
        assert_eq!(
            index.get(TagTarget::Vm, &MoRef::new("vm-54")),
            ["gold", "silver"]
        );
        assert_eq!(index.get(TagTarget::Host, &MoRef::new("host-37")), ["gold"]);
        assert!(
            index
                .get(TagTarget::Datastore, &MoRef::new("datastore-1"))
                .is_empty()
        );
    }

    #[tokio::test]
    async fn reuses_the_session_between_scrapes() {
        let server = legacy_server().await;
        let c = client(&server);
        c.tags().await.unwrap();
        c.tags().await.unwrap();
        let logins = server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path() == "/rest/com/vmware/cis/session")
            .count();
        assert_eq!(logins, 1);
    }

    #[tokio::test]
    async fn prefers_the_automation_api_when_present() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/session"))
            .respond_with(json_body(r#""tok-2""#))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/cis/tagging/tag"))
            .and(header("vmware-api-session-id", "tok-2"))
            .respond_with(json_body(r#"["t1","t2"]"#))
            .mount(&s)
            .await;
        Mock::given(method("POST")).and(path("/api/cis/tagging/tag-association")).and(query_param_is_missing("~action"))
            .respond_with(json_body(r#"[{"tag_id":"t1","object_ids":[{"id":"datastore-3","type":"Datastore"},{"id":"x-1","type":"Network"}]},{"tag_id":"t2","object_ids":[]}]"#))
            .mount(&s).await;
        Mock::given(method("GET"))
            .and(path("/api/cis/tagging/tag/t1"))
            .respond_with(json_body(r#"{"id":"t1","name":"tier1"}"#))
            .mount(&s)
            .await;
        let index = client(&s).tags().await.unwrap();
        assert_eq!(
            index.get(TagTarget::Datastore, &MoRef::new("datastore-3")),
            ["tier1"]
        );
    }

    #[tokio::test]
    async fn no_tags_means_an_empty_index_without_further_calls() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/session"))
            .respond_with(ResponseTemplate::new(405))
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/com/vmware/cis/session"))
            .respond_with(json_body(r#"{"value":"t"}"#))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/com/vmware/cis/tagging/tag"))
            .respond_with(json_body(r#"{"value":null}"#))
            .mount(&s)
            .await;
        assert_eq!(client(&s).tags().await.unwrap(), TagIndex::default());
        assert_eq!(s.received_requests().await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn bad_credentials_are_auth_errors() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(401))
            .mount(&s)
            .await;
        assert!(matches!(
            client(&s).tags().await,
            Err(RepositoryError::Auth(_))
        ));
    }

    #[tokio::test]
    async fn expired_session_logs_in_again_once() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/session"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/rest/com/vmware/cis/session"))
            .respond_with(json_body(r#"{"value":"t"}"#))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/com/vmware/cis/tagging/tag"))
            .respond_with(ResponseTemplate::new(401))
            .up_to_n_times(1)
            .with_priority(1)
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/rest/com/vmware/cis/tagging/tag"))
            .respond_with(json_body(r#"{"value":[]}"#))
            .with_priority(2)
            .mount(&s)
            .await;
        assert_eq!(client(&s).tags().await.unwrap(), TagIndex::default());
        let logins = s
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|r| r.url.path().ends_with("/session") && r.url.path().starts_with("/rest"))
            .count();
        assert_eq!(logins, 2);
    }

    #[tokio::test]
    async fn server_errors_and_bad_payloads_map_to_repository_errors() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/session"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&s)
            .await;
        assert!(matches!(
            client(&s).tags().await,
            Err(RepositoryError::Unavailable(_))
        ));

        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/session"))
            .respond_with(json_body("42"))
            .mount(&s)
            .await;
        assert!(matches!(
            client(&s).tags().await,
            Err(RepositoryError::Protocol(_))
        ));

        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/session"))
            .respond_with(json_body(r#""t""#))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/cis/tagging/tag"))
            .respond_with(json_body(r#"["a"]"#))
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/cis/tagging/tag-association"))
            .respond_with(json_body(r#"{"oops":1}"#))
            .mount(&s)
            .await;
        assert!(matches!(
            client(&s).tags().await,
            Err(RepositoryError::Protocol(_))
        ));

        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/session"))
            .respond_with(json_body(r#""t""#))
            .mount(&s)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/cis/tagging/tag"))
            .respond_with(ResponseTemplate::new(503))
            .mount(&s)
            .await;
        assert!(matches!(
            client(&s).tags().await,
            Err(RepositoryError::Unavailable(_))
        ));
    }

    #[tokio::test]
    async fn unreachable_server_is_unavailable() {
        let c = RestTagClient::new(
            reqwest::Client::new(),
            "http://127.0.0.1:1",
            "u".into(),
            SecretString::from("p".to_owned()),
        );
        assert!(matches!(
            c.tags().await,
            Err(RepositoryError::Unavailable(_))
        ));
        assert!(format!("{c:?}").contains("RestTagClient"));
    }
}
