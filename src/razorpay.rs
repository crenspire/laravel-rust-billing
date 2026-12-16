//! Razorpay's REST API: JSON bodies with HTTP basic authentication (key ID and key secret). See
//! the README for the fields to check against Razorpay's API reference.

use std::collections::BTreeMap;

use hmac::{Hmac, KeyInit, Mac};
use laravel::http::client::{self, PendingRequest};
use laravel::time::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::config::{BillingConfig, Provider};
use crate::error::BillingError;
use crate::models::status;
use crate::provider::{
    self, CheckoutSession, CustomerParams, Payment, PaymentParams, RemoteSubscription, SubscriptionParams,
    WebhookEvent, metadata, setting, unix,
};

fn request(config: &BillingConfig) -> Result<PendingRequest, BillingError> {
    let key_id = setting(config.razorpay_key_id.as_ref(), Provider::Razorpay, "RAZORPAY_KEY_ID")?;
    let secret = setting(
        config.razorpay_key_secret.as_ref(),
        Provider::Razorpay,
        "RAZORPAY_KEY_SECRET",
    )?;

    Ok(client::base_url(config.razorpay_api())
        .basic_auth(key_id, secret)
        .accept_json())
}

/// `POST /v1/customers`. With `fail_existing` `"0"`, Razorpay returns the existing customer with
/// the same details instead of failing.
pub(crate) async fn create_customer(config: &BillingConfig, params: CustomerParams) -> laravel::Result<String> {
    let mut body = json!({ "fail_existing": "0" });
    if let Some(name) = params.name {
        body["name"] = name.into();
    }
    if let Some(email) = params.email {
        body["email"] = email.into();
    }
    if !params.metadata.is_empty() {
        body["notes"] = json!(params.metadata);
    }

    #[derive(Deserialize)]
    struct Id {
        id: String,
    }
    let customer: Id = provider::send(Provider::Razorpay, request(config)?.post("/customers").json(body)).await?;

    Ok(customer.id)
}

/// The part of Razorpay's subscription entity the package reads.
#[derive(Debug, Deserialize)]
struct RazorpaySubscription {
    id: String,
    #[serde(default)]
    plan_id: String,
    #[serde(default)]
    customer_id: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    quantity: Option<i64>,
    #[serde(default)]
    start_at: Option<i64>,
    #[serde(default)]
    current_end: Option<i64>,
    #[serde(default)]
    ended_at: Option<i64>,
    #[serde(default)]
    end_at: Option<i64>,
    #[serde(default)]
    short_url: Option<String>,
    #[serde(default, deserialize_with = "metadata")]
    notes: BTreeMap<String, String>,
}

impl RazorpaySubscription {
    fn remote(self, now: Timestamp) -> RemoteSubscription {
        let mut trial_ends_at = None;
        let mut ends_at = None;
        let status = match self.status.as_str() {
            "created" => status::INCOMPLETE,
            "authenticated" => match unix(self.start_at).filter(|start| *start > now) {
                // The mandate is in place and the first charge waits for start_at, which is how
                // the package starts a trial.
                Some(start) => {
                    trial_ends_at = Some(start);
                    status::TRIALING
                }
                None => status::INCOMPLETE,
            },
            "active" => status::ACTIVE,
            "pending" => status::PAST_DUE,
            "halted" => status::UNPAID,
            "paused" => status::PAUSED,
            "cancelled" | "completed" => {
                ends_at = unix(self.ended_at).or_else(|| unix(self.end_at));
                status::CANCELED
            }
            "expired" => {
                ends_at = unix(self.ended_at);
                status::INCOMPLETE_EXPIRED
            }
            other => other,
        }
        .to_owned();

        RemoteSubscription {
            provider: Provider::Razorpay,
            id: self.id,
            customer_id: self.customer_id.filter(|id| !id.is_empty()),
            plan: self.plan_id,
            quantity: self.quantity.unwrap_or(1).max(1),
            status,
            provider_status: self.status,
            trial_ends_at,
            // A cancellation at the end of the cycle doesn't show in a running subscription's
            // entity, so syncing it keeps the stored ends_at.
            ends_at_unknown: ends_at.is_none(),
            ends_at,
            item_id: None,
            metadata: self.notes,
        }
    }
}

fn now() -> Timestamp {
    laravel::now().timestamp()
}

/// Creates a subscription (`POST /v1/subscriptions`) and returns its `short_url`, the hosted page
/// where the customer authorizes it.
pub(crate) async fn subscription_checkout(
    config: &BillingConfig,
    params: SubscriptionParams,
) -> laravel::Result<CheckoutSession> {
    let total_count = if params.total_count > 0 {
        params.total_count
    } else {
        config.razorpay_total_count
    };
    let mut body = json!({
        "plan_id": params.plan,
        "total_count": total_count,
        "quantity": params.quantity.max(1),
        "customer_notify": 1,
    });
    let start_at = (params.trial_days > 0).then(|| now().as_second() + i64::from(params.trial_days) * 86_400);
    if let Some(start_at) = start_at {
        body["start_at"] = start_at.into();
    }
    if !params.metadata.is_empty() {
        body["notes"] = json!(params.metadata);
    }

    let subscription: RazorpaySubscription =
        provider::send(Provider::Razorpay, request(config)?.post("/subscriptions").json(body)).await?;
    let id = subscription.id.clone();
    let url = subscription.short_url.clone().unwrap_or_default();
    let mut remote = subscription.remote(now());
    if remote.trial_ends_at.is_none() {
        remote.trial_ends_at = unix(start_at);
    }

    Ok(CheckoutSession {
        id,
        url,
        subscription: Some(remote),
    })
}

/// Creates a payment link (`POST /v1/payment_links`) for the amount and returns its
/// `short_url`.
pub(crate) async fn payment_checkout(
    config: &BillingConfig,
    params: PaymentParams,
) -> laravel::Result<CheckoutSession> {
    if params.price.is_some() {
        return Err(BillingError::Unsupported {
            provider: Provider::Razorpay,
            operation: "charging a price ID (give an amount instead)",
        }
        .into());
    }
    let mut body = json!({
        "amount": params.amount * params.quantity.max(1),
        "currency": params.currency.to_ascii_uppercase(),
        "description": params.description,
    });
    let mut customer = serde_json::Map::new();
    if let Some(name) = params.name {
        customer.insert("name".to_owned(), name.into());
    }
    if let Some(email) = params.email {
        customer.insert("email".to_owned(), email.into());
    }
    if !customer.is_empty() {
        body["customer"] = Value::Object(customer);
    }
    if let Some(url) = params.success_url {
        body["callback_url"] = url.into();
        body["callback_method"] = "get".into();
    }
    if !params.metadata.is_empty() {
        body["notes"] = json!(params.metadata);
    }

    #[derive(Deserialize)]
    struct Link {
        id: String,
        short_url: String,
    }
    let link: Link = provider::send(Provider::Razorpay, request(config)?.post("/payment_links").json(body)).await?;

    Ok(CheckoutSession {
        id: link.id,
        url: link.short_url,
        subscription: None,
    })
}

/// `GET /v1/subscriptions/{id}`.
pub(crate) async fn subscription(config: &BillingConfig, id: &str) -> laravel::Result<RemoteSubscription> {
    let subscription: RazorpaySubscription = provider::send(
        Provider::Razorpay,
        request(config)?.get("/subscriptions/{id}").url_parameters([("id", id)]),
    )
    .await?;

    Ok(subscription.remote(now()))
}

/// `POST /v1/subscriptions/{id}/cancel` with `cancel_at_cycle_end` `1` (at the end of the cycle)
/// or `0` (now). A subscription cancelled at the end of the cycle stays active, so its
/// `current_end` becomes its end.
pub(crate) async fn cancel(
    config: &BillingConfig,
    id: &str,
    at_cycle_end: bool,
) -> laravel::Result<RemoteSubscription> {
    let subscription: RazorpaySubscription = provider::send(
        Provider::Razorpay,
        request(config)?
            .post("/subscriptions/{id}/cancel")
            .url_parameters([("id", id)])
            .json(json!({ "cancel_at_cycle_end": i32::from(at_cycle_end) })),
    )
    .await?;
    let current_end = unix(subscription.current_end);
    let mut remote = subscription.remote(now());
    if at_cycle_end && remote.ends_at.is_none() {
        remote.ends_at = current_end;
        remote.ends_at_unknown = false;
    }

    Ok(remote)
}

/// The `X-Razorpay-Signature` Razorpay sends for `body`: the hex HMAC-SHA256 of the raw body with
/// the webhook secret.
#[must_use]
pub fn razorpay_signature(secret: &str, body: &[u8]) -> String {
    let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()) else {
        return String::new();
    };
    mac.update(body);

    hex::encode(&mac.finalize().into_bytes()[..])
}

/// Checks the `X-Razorpay-Signature` header against the raw body.
pub(crate) fn verify(config: &BillingConfig, header: Option<&str>, body: &[u8]) -> laravel::Result<()> {
    let secret = setting(
        config.razorpay_webhook_secret.as_ref(),
        Provider::Razorpay,
        "RAZORPAY_WEBHOOK_SECRET",
    )?;
    let expected = razorpay_signature(secret, body);
    match header {
        Some(signature) if bool::from(signature.as_bytes().ct_eq(expected.as_bytes())) => Ok(()),
        _ => Err(BillingError::InvalidSignature.into()),
    }
}

/// Reads a Razorpay event: `subscription.*` carries a subscription (and `subscription.charged` a
/// payment), `payment_link.paid` reports a one-off payment, and `payment.failed` a failed one.
/// The event's ID is the `X-Razorpay-Event-Id` header, or a hash of the body without one.
pub(crate) fn parse(event_id: Option<&str>, body: &[u8]) -> Result<WebhookEvent, BillingError> {
    let payload: Value = serde_json::from_slice(body).map_err(|_| BillingError::InvalidPayload)?;
    let kind = payload["event"]
        .as_str()
        .filter(|kind| !kind.is_empty())
        .ok_or(BillingError::InvalidPayload)?
        .to_owned();
    let id = event_id.filter(|id| !id.is_empty()).map_or_else(
        || format!("sha256:{}", hex::encode(&Sha256::digest(body)[..])),
        str::to_owned,
    );
    let mut event = WebhookEvent {
        provider: Provider::Razorpay,
        id,
        r#type: kind.clone(),
        subscription: None,
        fetch_subscription: None,
        payment: None,
        payment_failed: false,
        payload: payload.clone(),
    };

    let entities = &payload["payload"];
    if kind.starts_with("subscription.") && entities["subscription"]["entity"].is_object() {
        let subscription: RazorpaySubscription = serde_json::from_value(entities["subscription"]["entity"].clone())
            .map_err(|_| BillingError::InvalidPayload)?;
        event.subscription = Some(subscription.remote(now()));
    }
    let subscription_id = event.subscription.as_ref().map(|subscription| subscription.id.clone());

    let payment = |entity: &Value, notes: BTreeMap<String, String>| {
        let notes = if notes.is_empty() {
            metadata(entity["notes"].clone()).unwrap_or_default()
        } else {
            notes
        };
        Payment {
            provider: Provider::Razorpay,
            id: entity["id"].as_str().unwrap_or_default().to_owned(),
            customer_id: entity["customer_id"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned),
            subscription_id: subscription_id.clone(),
            amount: entity["amount"]
                .as_i64()
                .or_else(|| entity["amount_paid"].as_i64())
                .unwrap_or_default(),
            currency: entity["currency"].as_str().unwrap_or_default().to_ascii_lowercase(),
            metadata: notes,
        }
    };
    let payment_entity = &entities["payment"]["entity"];
    match kind.as_str() {
        "subscription.charged" if payment_entity.is_object() => {
            event.payment = Some(payment(payment_entity, BTreeMap::new()));
        }
        "payment_link.paid" => {
            let link = &entities["payment_link"]["entity"];
            let notes = metadata(link["notes"].clone()).unwrap_or_default();
            if payment_entity.is_object() {
                event.payment = Some(payment(payment_entity, notes));
            } else if link.is_object() {
                event.payment = Some(payment(link, notes));
            }
        }
        "payment.failed" if payment_entity.is_object() => {
            event.payment = Some(payment(payment_entity, BTreeMap::new()));
            event.payment_failed = true;
        }
        _ => {}
    }

    Ok(event)
}
