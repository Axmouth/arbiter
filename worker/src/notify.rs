//! Sends queued notification deliveries: one HTTP POST per delivery to its rule's address.
//!
//! Deliveries are written by the store together with the event they carry (see
//! `NotificationStore` and NOTIFICATIONS.md). This loop is the other half: it claims the
//! ones that are due, sends them, and reports back. Any number of nodes may run it; a
//! claim hides a delivery from the others for a lease, so each is sent by one node at a
//! time, and a node that dies mid-send only delays it.
//!
//! Delivery is at least once. A receiver that answered too slowly to be heard will see
//! the same delivery again and can recognise it by the `X-Arbiter-Delivery` header.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use arbiter_core::{ClaimedDelivery, DeliveryOutcome, Store};
use chrono::{Duration, Utc};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio_util::sync::CancellationToken;

use crate::{Secrets, resolve_ref};

/// How many deliveries one pass takes. They are sent at the same time.
const BATCH: u32 = 10;

/// How long a receiver gets to answer.
const REQUEST_TIMEOUT: StdDuration = StdDuration::from_secs(10);

/// How long a claimed delivery stays hidden from other nodes. Longer than a pass can
/// take, so that a delivery is not handed out again while it is still being sent.
const LEASE_SECS: u32 = 120;

/// The longest the loop sleeps when nothing is due and nothing wakes it. The wake-up on a
/// new delivery is best effort, so this bounds how late one can be noticed.
const IDLE_BACKSTOP: StdDuration = StdDuration::from_secs(30);

/// The wait before each further try, in seconds. A delivery is given up on when a try
/// fails and no wait is left: six tries spread over a little under three hours, which
/// rides out a receiver's restart or a short outage without sending for days.
const RETRY_WAITS_SECS: [i64; 5] = [30, 120, 600, 1800, 7200];

/// Header carrying the event kind, for receivers that route before parsing the body.
pub const HEADER_EVENT: &str = "X-Arbiter-Event";
/// Header carrying the delivery's id: the same on every try, so a receiver can tell a
/// repeat from a new event.
pub const HEADER_DELIVERY: &str = "X-Arbiter-Delivery";
/// Header carrying `sha256=<hex>`: the HMAC-SHA256 of the request body under the rule's
/// signing key. Present only when the rule has one.
pub const HEADER_SIGNATURE: &str = "X-Arbiter-Signature";

/// The wait before the try after `attempt` (counted from 1), or `None` when that was the
/// last one.
pub fn retry_wait(attempt: u32) -> Option<Duration> {
    let index = attempt.checked_sub(1)? as usize;
    RETRY_WAITS_SECS.get(index).map(|secs| Duration::seconds(*secs))
}

/// The value of [`HEADER_SIGNATURE`] for `body` under `key`.
pub fn signature(key: &[u8], body: &[u8]) -> String {
    // HMAC takes a key of any length, so this cannot fail.
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// Claims and sends deliveries until `stop` is set. A pass that is under way when it is
/// set is finished first; whatever else is queued stays queued for another node, or for
/// this one after a restart.
pub async fn run_notifier_loop(
    store: Arc<dyn Store + Send + Sync>,
    secrets: Secrets,
    stop: CancellationToken,
) {
    // Redirects are not followed: a POST redirected by 301 or 302 arrives as a GET
    // without its body, which would count as delivered while delivering nothing.
    let client = match reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()
    {
        Ok(client) => client,
        Err(e) => {
            tracing::error!("notifications are not sent: cannot build an HTTP client: {e}");
            return;
        }
    };

    while !stop.is_cancelled() {
        match store.claim_notification_deliveries(BATCH, LEASE_SECS).await {
            Ok(batch) if !batch.is_empty() => {
                let sends = batch.into_iter().map(|d| deliver(&store, &client, &secrets, d));
                futures::future::join_all(sends).await;
                // More may be due; look again before sleeping.
                continue;
            }
            Ok(_) => {}
            Err(e) => tracing::error!("claiming notification deliveries failed: {e:?}"),
        }

        let sleep_for = match store.next_notification_delivery_at().await {
            Ok(Some(due)) => (due - Utc::now())
                .to_std()
                .unwrap_or(StdDuration::ZERO)
                .clamp(StdDuration::from_millis(200), IDLE_BACKSTOP),
            _ => IDLE_BACKSTOP,
        };
        tokio::select! {
            _ = tokio::time::sleep(sleep_for) => {}
            _ = store.await_notification_deliveries() => {}
            _ = stop.cancelled() => {}
        }
    }
}

/// Sends one delivery and records what became of the try.
async fn deliver(
    store: &Arc<dyn Store + Send + Sync>,
    client: &reqwest::Client,
    secrets: &Secrets,
    delivery: ClaimedDelivery,
) {
    let id = delivery.id;
    let attempt = delivery.attempt;
    let outcome = match send(client, secrets, &delivery).await {
        Ok(status) => DeliveryOutcome::Delivered { status },
        Err((status, error)) => match retry_wait(attempt) {
            Some(wait) => {
                tracing::info!(
                    "notification {id}: try {attempt} failed ({error}), next in {}s",
                    wait.num_seconds()
                );
                DeliveryOutcome::Retry { at: Utc::now() + wait, status, error }
            }
            None => {
                tracing::warn!("notification {id}: given up after {attempt} tries ({error})");
                DeliveryOutcome::Failed { status, error }
            }
        },
    };
    if let Err(e) = store.finish_notification_delivery(id, outcome).await {
        // The delivery stays claimed until its lease runs out, and is then sent again.
        tracing::error!("notification {id}: could not record the outcome: {e:?}");
    }
}

/// One try. `Ok` is the status of an answer that counts as delivered (any 2xx). `Err` is
/// the status, if the receiver answered at all, and what to show as the reason.
async fn send(
    client: &reqwest::Client,
    secrets: &Secrets,
    delivery: &ClaimedDelivery,
) -> std::result::Result<u16, (Option<u16>, String)> {
    let body = serde_json::to_vec(&delivery.event)
        .map_err(|e| (None, format!("could not encode the event: {e}")))?;

    // The address may be kept in a secret, for receivers that put a token in it.
    let address = resolve_ref(secrets, Some(delivery.tenant_id), &delivery.url)
        .await
        .map_err(|e| (None, format!("address: {e}")))?;

    let mut request = client
        .post(address)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::USER_AGENT, concat!("arbiter/", env!("CARGO_PKG_VERSION")))
        .header(HEADER_EVENT, delivery.event.kind.to_string())
        .header(HEADER_DELIVERY, delivery.id.to_string());
    if let Some(reference) = &delivery.signing_secret {
        // A key that cannot be read is a failed try, not an unsigned request: a receiver
        // that checks signatures would reject it, and one that does not must not be sent
        // something the rule's owner believes is signed.
        let key = resolve_ref(secrets, Some(delivery.tenant_id), reference)
            .await
            .map_err(|e| (None, format!("signing key: {e}")))?;
        request = request.header(HEADER_SIGNATURE, signature(key.as_bytes(), &body));
    }

    match request.body(body).send().await {
        Ok(response) => {
            let status = response.status();
            if status.is_success() {
                Ok(status.as_u16())
            } else {
                Err((Some(status.as_u16()), format!("the receiver answered {status}")))
            }
        }
        // The address is left out of the stored reason: it may hold a token, in its
        // query or because the whole of it is kept in a secret.
        Err(e) => Err((None, format!("request failed: {}", e.without_url()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn six_tries_then_give_up() {
        let waits: Vec<i64> = (1..=5).map(|a| retry_wait(a).expect("a wait").num_seconds()).collect();
        assert_eq!(waits, [30, 120, 600, 1800, 7200]);
        assert!(retry_wait(6).is_none(), "the sixth failed try is the last");
        assert!(retry_wait(0).is_none(), "tries count from 1");
    }

    #[test]
    fn signature_matches_a_known_vector() {
        // RFC 4231, test case 2.
        assert_eq!(
            signature(b"Jefe", b"what do ya want for nothing?"),
            "sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }
}
