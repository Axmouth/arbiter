//! The notification sender against a receiver on a local socket, on the embedded SQLite
//! backend: a failed run arrives as a signed POST, a receiver that refuses is tried again
//! later, and an address nobody listens on is recorded as such.

use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use arbiter_core::{
    DEFAULT_TENANT_ID, DeliveryState, JobRunState, MisfirePolicy, NotificationDelivery,
    ResultStatus, Result, RetryConfig, RunOutcome, RunnerConfig, SecretResolver, Store,
};
use arbiter_store_sqlite::SqliteStore;
use arbiter_worker::notify::{HEADER_DELIVERY, HEADER_EVENT, HEADER_SIGNATURE, signature};
use arbiter_worker::run_notifier_loop;
use async_trait::async_trait;
use chrono::{Duration, Utc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

type StoreRef = Arc<dyn Store + Send + Sync>;

const KEY: &str = "a-signing-key";

/// Knows one secret, `hook-key`, in the default tenant.
struct OneSecret;

#[async_trait]
impl SecretResolver for OneSecret {
    async fn resolve_secret(&self, tenant: Uuid, name: &str) -> Result<String> {
        if tenant == DEFAULT_TENANT_ID && name == "hook-key" {
            Ok(KEY.to_string())
        } else {
            Err(arbiter_core::ArbiterError::NotFound(format!("secret {name}")))
        }
    }
}

/// One request as the receiver saw it.
#[derive(Clone, Debug)]
struct Received {
    request_line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Received {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// A receiver that records each request and answers with `status`. Returns its address.
async fn receiver(status: u16) -> (String, Arc<Mutex<Vec<Received>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read the head, then as much body as Content-Length announces.
                let (head_end, length) = loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_string();
                        let length = head
                            .lines()
                            .filter_map(|l| l.split_once(':'))
                            .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                            .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        break (pos + 4, length);
                    }
                };
                while buf.len() < head_end + length {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                }
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let mut lines = head.lines();
                let request_line = lines.next().unwrap_or("").to_string();
                let headers = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
                    .collect();
                log.lock().unwrap().push(Received {
                    request_line,
                    headers,
                    body: buf[head_end..].to_vec(),
                });
                let reply = format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}/hooks/arbiter?team=ops"), seen)
}

async fn fresh_store() -> StoreRef {
    let path = std::env::temp_dir().join(format!("arbiter_notify_{}.db", Uuid::new_v4().simple()));
    Arc::new(SqliteStore::connect(path.to_str().expect("utf-8 temp path")).await.expect("connect"))
}

/// Creates a job, runs it to a failed end, and returns the run's id.
async fn failed_run(store: &StoreRef, name: &str) -> Uuid {
    let job = store
        .create_job(
            DEFAULT_TENANT_ID,
            name,
            None,
            RunnerConfig::Shell { command: "exit 3".into(), working_dir: None, timeout_sec: None },
            1,
            MisfirePolicy::RunImmediately,
            RetryConfig::default(),
        )
        .await
        .expect("create_job");
    store.enable_job(job.id).await.expect("enable_job");
    store
        .insert_job_run_if_missing(job.id, Utc::now() - Duration::seconds(5))
        .await
        .expect("insert run");
    let worker = Uuid::new_v4();
    store.insert_worker(worker, "test", "test", "test", 0).await.expect("insert_worker");
    let run = store.claim_job_runs(worker, 1).await.expect("claim")[0].id;
    store
        .finalize_run(
            run,
            JobRunState::Failed,
            RunOutcome {
                status: Some(ResultStatus::Failed),
                exit_code: Some(3),
                error: Some("the export could not be written".into()),
                error_media_type: Some("text/plain".into()),
                ..Default::default()
            },
        )
        .await
        .expect("finalize_run");
    run
}

/// Runs the sender until the rule's one delivery has been tried, and returns it.
async fn after_one_try(store: &StoreRef, rule: Uuid) -> NotificationDelivery {
    let stop = CancellationToken::new();
    let secrets: arbiter_worker::Secrets = Some(Arc::new(OneSecret));
    let sender = tokio::spawn(run_notifier_loop(store.clone(), secrets, stop.clone()));
    let mut tried = None;
    for _ in 0..600 {
        let list = store.list_notification_deliveries(rule, 10).await.expect("list");
        assert_eq!(list.len(), 1, "one delivery for the rule");
        if list[0].attempts > 0 && (list[0].state != DeliveryState::Pending || list[0].last_error.is_some()) {
            tried = Some(list[0].clone());
            break;
        }
        tokio::time::sleep(StdDuration::from_millis(25)).await;
    }
    stop.cancel();
    tokio::time::timeout(StdDuration::from_secs(15), sender)
        .await
        .expect("the sender stops when told to")
        .expect("the sender did not panic");
    tried.expect("the delivery was never tried")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_run_arrives_as_a_signed_post() {
    let store = fresh_store().await;
    let (url, seen) = receiver(200).await;
    let rule = store
        .create_notification_rule(DEFAULT_TENANT_ID, "ops", None, &url, Some("secret:hook-key"))
        .await
        .expect("create rule")
        .id;
    let run = failed_run(&store, "nightly-export").await;

    let delivery = after_one_try(&store, rule).await;
    assert_eq!(delivery.state, DeliveryState::Delivered);
    assert_eq!((delivery.attempts, delivery.response_status), (1, Some(200)));
    assert!(delivery.last_error.is_none());

    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "sent once");
    let r = &requests[0];
    assert_eq!(r.request_line, "POST /hooks/arbiter?team=ops HTTP/1.1", "the address as given");
    assert_eq!(r.header("content-type"), Some("application/json"));
    assert_eq!(r.header(HEADER_EVENT), Some("run.failed"));
    assert_eq!(r.header(HEADER_DELIVERY), Some(delivery.id.to_string().as_str()));
    assert_eq!(
        r.header(HEADER_SIGNATURE),
        Some(signature(KEY.as_bytes(), &r.body).as_str()),
        "the signature is over the body exactly as sent"
    );
    assert!(r.header("user-agent").unwrap_or("").starts_with("arbiter/"));

    let body: serde_json::Value = serde_json::from_slice(&r.body).expect("a JSON body");
    assert_eq!(body["kind"], "run.failed");
    assert_eq!(body["job"]["name"], "nightly-export");
    assert_eq!(body["run"]["id"], run.to_string());
    assert_eq!(body["run"]["exitCode"], 3);
    assert_eq!(body["run"]["error"], "the export could not be written");
    assert_eq!(body["id"], delivery.event.id.to_string());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refusal_is_recorded_and_tried_again_later() {
    let store = fresh_store().await;
    let (url, seen) = receiver(503).await;
    let rule = store
        .create_notification_rule(DEFAULT_TENANT_ID, "ops", None, &url, None)
        .await
        .expect("create rule")
        .id;
    failed_run(&store, "refused").await;

    let delivery = after_one_try(&store, rule).await;
    assert_eq!(delivery.state, DeliveryState::Pending, "not given up on after one try");
    assert_eq!((delivery.attempts, delivery.response_status), (1, Some(503)));
    assert!(delivery.last_error.as_deref().unwrap_or("").contains("503"));

    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "not hammered: the next try waits");
    assert!(requests[0].header(HEADER_SIGNATURE).is_none(), "a rule without a key sends unsigned");

    let next = store.next_notification_delivery_at().await.expect("next").expect("pending");
    let wait = next - Utc::now();
    assert!(
        wait > Duration::seconds(15) && wait <= Duration::seconds(30),
        "the second try comes after the first wait: {wait}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_address_nobody_listens_on_is_recorded_without_its_query() {
    let store = fresh_store().await;
    // Bind and drop, to get a port that refuses connections.
    let port = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        l.local_addr().expect("addr").port()
    };
    let url = format!("http://127.0.0.1:{port}/hook?token=not-for-the-log");
    let rule = store
        .create_notification_rule(DEFAULT_TENANT_ID, "ops", None, &url, None)
        .await
        .expect("create rule")
        .id;
    failed_run(&store, "unreachable").await;

    let delivery = after_one_try(&store, rule).await;
    assert_eq!(delivery.state, DeliveryState::Pending);
    assert_eq!(delivery.response_status, None, "nobody answered");
    let error = delivery.last_error.expect("a reason");
    assert!(error.contains("request failed"), "{error}");
    assert!(!error.contains("not-for-the-log"), "the address is not copied into the error: {error}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_signing_key_fails_the_try_instead_of_sending_unsigned() {
    let store = fresh_store().await;
    let (url, seen) = receiver(200).await;
    let rule = store
        .create_notification_rule(DEFAULT_TENANT_ID, "ops", None, &url, Some("secret:no-such-key"))
        .await
        .expect("create rule")
        .id;
    failed_run(&store, "unsigned").await;

    let delivery = after_one_try(&store, rule).await;
    assert_eq!(delivery.state, DeliveryState::Pending);
    assert!(delivery.last_error.as_deref().unwrap_or("").contains("signing key"));
    assert!(seen.lock().unwrap().is_empty(), "nothing was sent");
}
