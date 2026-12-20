use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::retry::{RetryPolicy, RetryableError, retry_read};
use crate::security::redact_url;

const REQUEST_PAGE_LIMIT: usize = 50;
const MAX_PAGES: usize = 1000;
const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct ApiUser {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub key: String,
    #[serde(rename = "emailAddress", default)]
    pub email_address: String,
    #[serde(rename = "displayName", default)]
    pub display_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct ApiTimestamp {
    #[serde(rename = "epochMillis", default)]
    pub epoch_millis: Option<i64>,
    #[serde(default)]
    pub iso8601: String,
}

impl ApiTimestamp {
    pub fn millis(&self) -> Result<i64> {
        if let Some(millis) = self.epoch_millis {
            return Ok(millis);
        }
        let parsed = jiff::Timestamp::strptime("%Y-%m-%dT%H:%M:%S%z", &self.iso8601)
            .with_context(|| format!("parsing API timestamp {}", self.iso8601))?;
        Ok(parsed.as_millisecond())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct CurrentStatus {
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RequestField {
    #[serde(rename = "fieldId")]
    pub field_id: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Request {
    #[serde(rename = "issueKey")]
    pub key: String,
    #[serde(rename = "requestTypeId", default)]
    pub request_type_id: String,
    #[serde(rename = "serviceDeskId", default)]
    pub service_desk_id: String,
    #[serde(rename = "createdDate")]
    pub created_date: ApiTimestamp,
    #[serde(rename = "currentStatus", default)]
    pub current_status: CurrentStatus,
    #[serde(default)]
    pub reporter: ApiUser,
    #[serde(rename = "requestFieldValues", default)]
    pub request_field_values: Vec<RequestField>,
}

impl Request {
    pub fn field(&self, field_id: &str) -> Option<&RequestField> {
        self.request_field_values
            .iter()
            .find(|field| field.field_id == field_id)
    }

    pub fn field_label(&self, field_id: &str) -> Option<String> {
        self.field(field_id)
            .and_then(|field| value_label(&field.value))
    }

    pub fn summary(&self) -> String {
        self.field("summary")
            .and_then(|field| field.value.as_str())
            .unwrap_or("")
            .to_owned()
    }

    pub fn components(&self) -> Vec<String> {
        self.field("components")
            .and_then(|field| field.value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("name").and_then(Value::as_str).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn assignee(&self) -> Option<String> {
        self.request_field_values
            .iter()
            .find(|field| field.label.to_ascii_lowercase().contains("assignee"))
            .and_then(|field| value_display(&field.value))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Comment {
    #[serde(default)]
    pub id: String,
    #[serde(default = "default_true")]
    pub public: bool,
    #[serde(default)]
    pub author: ApiUser,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub created: ApiTimestamp,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ValidValue {
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct RequestTypeField {
    #[serde(rename = "fieldId")]
    pub field_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(rename = "validValues", default)]
    pub valid_values: Vec<ValidValue>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CreateRequestPayload {
    #[serde(rename = "serviceDeskId")]
    pub service_desk_id: String,
    #[serde(rename = "requestTypeId")]
    pub request_type_id: String,
    #[serde(rename = "requestFieldValues")]
    pub request_field_values: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct CreatedRequest {
    #[serde(rename = "issueKey", default)]
    pub issue_key: String,
}

#[derive(Debug, Deserialize)]
struct Page<T> {
    values: Vec<T>,
    #[serde(rename = "isLastPage", default)]
    is_last_page: bool,
}

#[derive(Debug, Deserialize)]
struct RequestTypeFieldsResponse {
    #[serde(rename = "requestTypeFields", default)]
    request_type_fields: Vec<RequestTypeField>,
}

pub trait Transport {
    fn get_json(&self, url: &str) -> Result<Value>;
    fn post_json(&self, url: &str, body: &Value) -> Result<Value>;
}

pub struct UreqTransport {
    agent: ureq::Agent,
    token: String,
}

impl UreqTransport {
    pub fn new(token: String) -> Self {
        Self::with_insecure_http(token, false)
    }

    pub fn with_insecure_http(token: String, allow_insecure_http: bool) -> Self {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_recv_response(Some(Duration::from_secs(15)))
            .timeout_recv_body(Some(Duration::from_secs(15)))
            .max_redirects(0)
            .http_status_as_error(false)
            .https_only(!allow_insecure_http)
            .build();
        Self {
            agent: config.into(),
            token,
        }
    }

    fn authorization(&self) -> String {
        format!("Bearer {}", self.token)
    }
}

impl UreqTransport {
    fn status_error(
        method: &str,
        redacted: &str,
        response: &ureq::http::Response<ureq::Body>,
    ) -> Option<anyhow::Error> {
        let status = response.status().as_u16();
        if status < 400 {
            return None;
        }
        let retry_after = response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map(Duration::from_secs);
        let message = format!("{method} {redacted} returned HTTP {status}");
        if status == 429 || status >= 500 {
            Some(anyhow::Error::new(RetryableError {
                retry_after,
                message,
            }))
        } else {
            Some(anyhow::anyhow!(message))
        }
    }
}

impl Transport for UreqTransport {
    fn get_json(&self, url: &str) -> Result<Value> {
        let redacted = redact_url(url);
        let mut response = self
            .agent
            .get(url)
            .header("Authorization", &self.authorization())
            .header("Accept", "application/json")
            .call()
            .with_context(|| format!("GET {redacted}"))?;
        if let Some(error) = Self::status_error("GET", &redacted, &response) {
            return Err(error);
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
            .with_context(|| format!("reading JSON from {redacted}"))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parsing JSON from {redacted}"))
    }

    fn post_json(&self, url: &str, body: &Value) -> Result<Value> {
        let redacted = redact_url(url);
        let mut response = self
            .agent
            .post(url)
            .header("Authorization", &self.authorization())
            .header("Accept", "application/json")
            .send_json(body)
            .with_context(|| format!("POST {redacted}"))?;
        if let Some(error) = Self::status_error("POST", &redacted, &response) {
            return Err(error);
        }
        let bytes = response
            .body_mut()
            .with_config()
            .limit(MAX_RESPONSE_BYTES)
            .read_to_vec()
            .with_context(|| format!("reading JSON from {redacted}"))?;
        serde_json::from_slice(&bytes).with_context(|| format!("parsing JSON from {redacted}"))
    }
}

pub struct HttpServiceDeskClient<T> {
    base_url: String,
    service_desk_id: u64,
    transport: T,
    retry_policy: RetryPolicy,
}

impl<T: Transport> HttpServiceDeskClient<T> {
    pub fn new(base_url: impl Into<String>, service_desk_id: u64, transport: T) -> Self {
        Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            service_desk_id,
            transport,
            retry_policy: RetryPolicy::default(),
        }
    }

    pub fn with_retry_policy(mut self, retry_policy: RetryPolicy) -> Self {
        self.retry_policy = retry_policy;
        self
    }

    fn get_with_retry(&self, url: &str) -> Result<Value> {
        retry_read(
            &self.retry_policy,
            || self.transport.get_json(url),
            |delay| {
                eprintln!(
                    "warning: retrying GET {} after {}ms",
                    redact_url(url),
                    delay.as_millis()
                );
                std::thread::sleep(delay);
            },
        )
    }

    fn request_url(&self, request_key: &str, suffix: &str) -> Result<String> {
        validate_request_key(request_key)?;
        Ok(format!(
            "{}/rest/servicedeskapi/request/{}{suffix}",
            self.base_url,
            encode_path_segment(request_key)
        ))
    }
}

fn validate_request_key(request_key: &str) -> Result<()> {
    let valid = request_key.strip_prefix("SD-").is_some_and(|rest| {
        !rest.is_empty() && rest.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    });
    if !valid {
        bail!("invalid request key {request_key:?}");
    }
    Ok(())
}

fn encode_path_segment(raw: &str) -> String {
    let mut encoded = String::new();
    for byte in raw.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

impl<T: Transport> ServiceDeskApi for HttpServiceDeskClient<T> {
    fn list_requests(&self) -> Result<Vec<Request>> {
        let mut start = 0;
        let mut requests = Vec::new();
        for _ in 0..MAX_PAGES {
            let url = format!(
                "{}/rest/servicedeskapi/request?requestOwnership=ALL_REQUESTS&limit={REQUEST_PAGE_LIMIT}&start={start}",
                self.base_url
            );
            let redacted = redact_url(&url);
            let page: Page<Request> = serde_json::from_value(
                self.get_with_retry(&url)
                    .with_context(|| format!("listing requests at {redacted}"))?,
            )
            .context("parsing request page")?;
            let count = page.values.len();
            requests.extend(page.values);
            if page.is_last_page || count == 0 {
                return Ok(requests);
            }
            start += count;
        }
        bail!("listing requests exceeded {MAX_PAGES} pages")
    }

    fn list_comments(&self, request_key: &str) -> Result<Vec<Comment>> {
        let mut start = 0;
        let mut comments = Vec::new();
        for _ in 0..MAX_PAGES {
            let url = format!(
                "{}?limit={REQUEST_PAGE_LIMIT}&start={start}",
                self.request_url(request_key, "/comment")?
            );
            let redacted = redact_url(&url);
            let page: Page<Comment> = serde_json::from_value(
                self.get_with_retry(&url)
                    .with_context(|| format!("listing comments at {redacted}"))?,
            )
            .context("parsing comment page")?;
            let count = page.values.len();
            comments.extend(page.values);
            if page.is_last_page || count == 0 {
                comments.sort_by_key(|comment| comment.created.millis().unwrap_or_default());
                return Ok(comments);
            }
            start += count;
        }
        bail!("listing comments for {request_key} exceeded {MAX_PAGES} pages")
    }

    fn get_request_type_fields(&self, request_type_id: &str) -> Result<Vec<RequestTypeField>> {
        if request_type_id.trim().is_empty() {
            bail!("request type id is empty");
        }
        let url = format!(
            "{}/rest/servicedeskapi/servicedesk/{}/requesttype/{}/field",
            self.base_url,
            self.service_desk_id,
            encode_path_segment(request_type_id)
        );
        let redacted = redact_url(&url);
        let response: RequestTypeFieldsResponse = serde_json::from_value(
            self.get_with_retry(&url)
                .with_context(|| format!("fetching request type fields at {redacted}"))?,
        )
        .context("parsing request type fields")?;
        Ok(response.request_type_fields)
    }

    fn add_comment(&self, request_key: &str, body: &str) -> Result<()> {
        let url = self.request_url(request_key, "/comment")?;
        let payload = json!({"body": body, "public": true});
        self.transport
            .post_json(&url, &payload)
            .with_context(|| format!("adding comment to {request_key}"))?;
        Ok(())
    }

    fn create_request(&self, payload: &CreateRequestPayload) -> Result<CreatedRequest> {
        let url = format!("{}/rest/servicedeskapi/request", self.base_url);
        let value = serde_json::to_value(payload).context("serializing request payload")?;
        let redacted = redact_url(&url);
        let created: CreatedRequest = serde_json::from_value(
            self.transport
                .post_json(&url, &value)
                .with_context(|| format!("creating request at {redacted}"))?,
        )
        .context("parsing created request response")?;
        if created.issue_key.is_empty() {
            bail!("create request response missing issueKey");
        }
        Ok(created)
    }
}

pub trait ServiceDeskApi {
    fn list_requests(&self) -> Result<Vec<Request>>;
    fn list_comments(&self, request_key: &str) -> Result<Vec<Comment>>;
    fn get_request_type_fields(&self, request_type_id: &str) -> Result<Vec<RequestTypeField>>;
    fn add_comment(&self, request_key: &str, body: &str) -> Result<()>;
    fn create_request(&self, payload: &CreateRequestPayload) -> Result<CreatedRequest>;
}

pub fn ticket_url(base_url: &str, service_desk_id: &str, request_key: &str) -> String {
    format!(
        "{}/servicedesk/customer/portal/{service_desk_id}/{request_key}",
        base_url.trim_end_matches('/')
    )
}

pub fn value_label(value: &Value) -> Option<String> {
    value
        .as_str()
        .map(str::to_owned)
        .or_else(|| {
            value
                .get("value")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .or_else(|| value.get("name").and_then(Value::as_str).map(str::to_owned))
}

pub fn value_display(value: &Value) -> Option<String> {
    value_label(value).or_else(|| {
        value
            .get("displayName")
            .and_then(Value::as_str)
            .map(str::to_owned)
    })
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;

    use super::*;

    struct MockTransport {
        responses: RefCell<VecDeque<Value>>,
        requests: RefCell<Vec<(String, Option<Value>)>>,
    }

    impl MockTransport {
        fn new(responses: Vec<Value>) -> Self {
            Self {
                responses: RefCell::new(responses.into()),
                requests: RefCell::new(Vec::new()),
            }
        }
    }

    impl Transport for MockTransport {
        fn get_json(&self, url: &str) -> Result<Value> {
            self.requests.borrow_mut().push((url.to_owned(), None));
            self.responses
                .borrow_mut()
                .pop_front()
                .context("no mock response")
        }

        fn post_json(&self, url: &str, body: &Value) -> Result<Value> {
            self.requests
                .borrow_mut()
                .push((url.to_owned(), Some(body.clone())));
            self.responses
                .borrow_mut()
                .pop_front()
                .context("no mock response")
        }
    }

    fn request_json() -> Value {
        json!({
            "issueKey": "SD-1",
            "requestTypeId": "18",
            "serviceDeskId": "1",
            "createdDate": {"epochMillis": 1000},
            "currentStatus": {"status": "Waiting for support"},
            "reporter": {"name": "requester@example.com", "emailAddress": "requester@example.com", "displayName": "Requester"},
            "requestFieldValues": [
                {"fieldId": "summary", "label": "Summary", "value": "Help"},
                {"fieldId": "components", "label": "Select a system", "value": [{"id": "10005", "name": "Email"}]},
                {"fieldId": "customfield_10202", "label": "Impact", "value": {"id": "10005", "value": "Medium"}}
            ]
        })
    }

    #[test]
    fn list_requests_paginates_and_parses_fields() {
        let transport = MockTransport::new(vec![
            json!({"values": [request_json()], "isLastPage": false}),
            json!({"values": [request_json()], "isLastPage": true}),
        ]);
        let client = HttpServiceDeskClient::new("https://sd.example", 1, transport);
        let requests = client.list_requests().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].key, "SD-1");
        assert_eq!(requests[0].summary(), "Help");
        assert_eq!(requests[0].components(), vec!["Email"]);
        assert_eq!(
            requests[0].field_label("customfield_10202").as_deref(),
            Some("Medium")
        );
        let seen = client.transport.requests.borrow();
        assert!(seen[0].0.contains("start=0"));
        assert!(seen[1].0.contains("start=1"));
    }

    #[test]
    fn list_comments_paginates_and_sorts_by_time() {
        let transport = MockTransport::new(vec![
            json!({"values": [
                {"id": "2", "public": true, "body": "later", "created": {"epochMillis": 200}, "author": {"name": "it"}}
            ], "isLastPage": false}),
            json!({"values": [
                {"id": "1", "public": true, "body": "earlier", "created": {"epochMillis": 100}, "author": {"name": "requester@example.com"}}
            ], "isLastPage": true}),
        ]);
        let client = HttpServiceDeskClient::new("https://sd.example", 1, transport);
        let comments = client.list_comments("SD-1").unwrap();
        assert_eq!(comments.len(), 2);
        assert_eq!(comments[0].id, "1");
        assert_eq!(comments[1].id, "2");
    }

    #[test]
    fn reads_request_type_fields() {
        let transport = MockTransport::new(vec![json!({
            "requestTypeFields": [{
                "fieldId": "customfield_10202",
                "name": "Impact",
                "validValues": [{"value": "10004", "label": "High"}]
            }]
        })]);
        let client = HttpServiceDeskClient::new("https://sd.example", 1, transport);
        let fields = client.get_request_type_fields("18").unwrap();
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].valid_values[0].label, "High");
    }

    #[test]
    fn adds_public_comment() {
        let transport = MockTransport::new(vec![json!({})]);
        let client = HttpServiceDeskClient::new("https://sd.example", 1, transport);
        client.add_comment("SD-1", "hello").unwrap();
        let requests = client.transport.requests.borrow();
        assert_eq!(
            requests[0].0,
            "https://sd.example/rest/servicedeskapi/request/SD-1/comment"
        );
        assert_eq!(
            requests[0].1,
            Some(json!({"body": "hello", "public": true}))
        );
    }

    #[test]
    fn creates_request_and_reads_key() {
        let transport = MockTransport::new(vec![json!({"issueKey": "SD-2"})]);
        let client = HttpServiceDeskClient::new("https://sd.example", 1, transport);
        let mut fields = BTreeMap::new();
        fields.insert("summary".to_owned(), json!("Reminder"));
        let payload = CreateRequestPayload {
            service_desk_id: "1".to_owned(),
            request_type_id: "18".to_owned(),
            request_field_values: fields,
        };
        let created = client.create_request(&payload).unwrap();
        assert_eq!(created.issue_key, "SD-2");
        let requests = client.transport.requests.borrow();
        assert_eq!(
            requests[0].0,
            "https://sd.example/rest/servicedeskapi/request"
        );
        assert_eq!(
            requests[0].1.as_ref().unwrap()["requestFieldValues"]["summary"],
            json!("Reminder")
        );
    }

    #[test]
    fn create_request_rejects_missing_key() {
        let transport = MockTransport::new(vec![json!({})]);
        let client = HttpServiceDeskClient::new("https://sd.example", 1, transport);
        let payload = CreateRequestPayload {
            service_desk_id: "1".to_owned(),
            request_type_id: "18".to_owned(),
            request_field_values: BTreeMap::new(),
        };
        assert!(client.create_request(&payload).is_err());
    }

    #[test]
    fn timestamp_parses_iso8601_when_epoch_missing() {
        let timestamp = ApiTimestamp {
            epoch_millis: None,
            iso8601: "2026-12-17T10:56:57+0000".to_owned(),
        };
        assert_eq!(timestamp.millis().unwrap(), 1797505017000);
        let bad = ApiTimestamp {
            epoch_millis: None,
            iso8601: "not-a-date".to_owned(),
        };
        assert!(bad.millis().is_err());
    }

    struct RepeatingTransport;

    impl Transport for RepeatingTransport {
        fn get_json(&self, _url: &str) -> Result<Value> {
            Ok(json!({
                "values": [{"id": "1", "public": true, "body": "x"}],
                "isLastPage": false
            }))
        }

        fn post_json(&self, _url: &str, _body: &Value) -> Result<Value> {
            Ok(json!({}))
        }
    }

    #[test]
    fn list_requests_rejects_endless_pagination() {
        let client = HttpServiceDeskClient::new("https://sd.example", 1, RepeatingTransport);
        assert!(client.list_requests().is_err());
    }

    #[test]
    fn request_keys_are_validated_and_path_segments_encoded() {
        let transport = MockTransport::new(vec![json!({"requestTypeFields": []})]);
        let client = HttpServiceDeskClient::new("https://sd.example", 1, transport);
        assert!(client.list_comments("../admin").is_err());
        assert!(client.list_comments("SD-1/../admin").is_err());
        client.get_request_type_fields("18/x").unwrap();
        assert!(
            client.transport.requests.borrow()[0]
                .0
                .ends_with("/requesttype/18%2Fx/field")
        );
    }

    struct RetryTransport {
        calls: std::cell::Cell<usize>,
        failures: usize,
        retryable: bool,
    }

    impl Transport for RetryTransport {
        fn get_json(&self, _url: &str) -> Result<Value> {
            self.calls.set(self.calls.get() + 1);
            if self.calls.get() <= self.failures {
                if self.retryable {
                    Err(anyhow::Error::new(RetryableError {
                        retry_after: Some(Duration::ZERO),
                        message: "HTTP 429".to_owned(),
                    }))
                } else {
                    anyhow::bail!("HTTP 404")
                }
            } else {
                Ok(json!({"values": [], "isLastPage": true}))
            }
        }

        fn post_json(&self, _url: &str, _body: &Value) -> Result<Value> {
            Ok(json!({}))
        }
    }

    #[test]
    fn service_desk_retries_retryable_reads_and_stops_on_non_retryable() {
        let policy = RetryPolicy {
            max_attempts: 3,
            base_delay: Duration::ZERO,
            max_delay: Duration::ZERO,
        };
        let retry = RetryTransport {
            calls: std::cell::Cell::new(0),
            failures: 2,
            retryable: true,
        };
        let client = HttpServiceDeskClient::new("https://sd.example", 1, retry)
            .with_retry_policy(policy.clone());
        assert!(client.list_requests().is_ok());
        assert_eq!(client.transport.calls.get(), 3);

        let permanent = RetryTransport {
            calls: std::cell::Cell::new(0),
            failures: 1,
            retryable: false,
        };
        let client = HttpServiceDeskClient::new("https://sd.example", 1, permanent)
            .with_retry_policy(policy);
        assert!(client.list_requests().is_err());
        assert_eq!(client.transport.calls.get(), 1);
    }
}
