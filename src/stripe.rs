//! Stripe's REST API: form-encoded requests with a bearer secret key. See the README for the
//! fields to check against Stripe's API reference.

use std::collections::BTreeMap;

use hmac::{Hmac, KeyInit, Mac};
use laravel::http::client::{self, PendingRequest};
use serde::Deserialize;
use sha2::Sha256;
use subtle::ConstantTimeEq;

use crate::config::{BillingConfig, Provider};
use crate::error::BillingError;
use crate::models::status;
use crate::provider::{
    self, CheckoutSession, CustomerParams, Payment, PaymentParams, RemoteSubscription, SubscriptionParams,
    WebhookEvent, metadata, setting, unix,
};

type Form = Vec<(String, String)>;

fn request(config: &BillingConfig) -> Result<PendingRequest, BillingError> {
    let secret = setting(config.stripe_secret.as_ref(), Provider::Stripe, "STRIPE_SECRET")?;
    let mut request = client::base_url(config.stripe_api()).token(secret).accept_json();
    if let Some(version) = config.stripe_api_version.as_deref().filter(|v| !v.is_empty()) {
        request = request.header("Stripe-Version", version);
    }

    Ok(request)
}

fn push(form: &mut Form, key: impl Into<String>, value: impl Into<String>) {
    form.push((key.into(), value.into()));
}

fn push_some(form: &mut Form, key: &str, value: Option<&String>) {
    if let Some(value) = value.filter(|v| !v.is_empty()) {
        push(form, key, value.clone());
    }
}

fn push_metadata(form: &mut Form, prefix: &str, metadata: &BTreeMap<String, String>) {
    for (key, value) in metadata {
        push(form, format!("{prefix}[{key}]"), value.clone());
    }
}

#[derive(Deserialize)]
struct Id {
    id: String,
}

#[derive(Deserialize)]
struct Session {
    id: String,
    #[serde(default)]
    url: Option<String>,
}

/// `POST /v1/customers`.
pub(crate) async fn create_customer(config: &BillingConfig, params: CustomerParams) -> laravel::Result<String> {
    let mut form = Form::new();
    push_some(&mut form, "email", params.email.as_ref());
    push_some(&mut form, "name", params.name.as_ref());
    push_metadata(&mut form, "metadata", &params.metadata);

    let customer: Id = provider::send(Provider::Stripe, request(config)?.post("/customers").form(form)).await?;

    Ok(customer.id)
}

/// `POST /v1/checkout/sessions` in subscription mode.
pub(crate) async fn subscription_checkout(
    config: &BillingConfig,
    params: SubscriptionParams,
) -> laravel::Result<CheckoutSession> {
    let mut form = Form::new();
    push(&mut form, "mode", "subscription");
    push(&mut form, "line_items[0][price]", params.plan.clone());
    push(&mut form, "line_items[0][quantity]", params.quantity.max(1).to_string());
    push_some(&mut form, "success_url", params.success_url.as_ref());
    push_some(&mut form, "cancel_url", params.cancel_url.as_ref());
    push_some(&mut form, "customer", params.customer_id.as_ref());
    if params.trial_days > 0 {
        push(
            &mut form,
            "subscription_data[trial_period_days]",
            params.trial_days.to_string(),
        );
    }
    push_metadata(&mut form, "subscription_data[metadata]", &params.metadata);
    push_metadata(&mut form, "metadata", &params.metadata);

    let session: Session =
        provider::send(Provider::Stripe, request(config)?.post("/checkout/sessions").form(form)).await?;

    Ok(CheckoutSession {
        id: session.id,
        url: session.url.unwrap_or_default(),
        subscription: None,
    })
}

/// `POST /v1/checkout/sessions` in payment mode, for a price or an amount with inline
/// `price_data`.
pub(crate) async fn payment_checkout(
    config: &BillingConfig,
    params: PaymentParams,
) -> laravel::Result<CheckoutSession> {
    let mut form = Form::new();
    push(&mut form, "mode", "payment");
    push(&mut form, "line_items[0][quantity]", params.quantity.max(1).to_string());
    match &params.price {
        Some(price) => push(&mut form, "line_items[0][price]", price.clone()),
        None => {
            push(
                &mut form,
                "line_items[0][price_data][currency]",
                params.currency.to_ascii_lowercase(),
            );
            push(
                &mut form,
                "line_items[0][price_data][unit_amount]",
                params.amount.to_string(),
            );
            push(
                &mut form,
                "line_items[0][price_data][product_data][name]",
                params.description.clone(),
            );
        }
    }
    push_some(&mut form, "success_url", params.success_url.as_ref());
    push_some(&mut form, "cancel_url", params.cancel_url.as_ref());
    match &params.customer_id {
        Some(customer) => push(&mut form, "customer", customer.clone()),
        None => push_some(&mut form, "customer_email", params.email.as_ref()),
    }
    push_metadata(&mut form, "metadata", &params.metadata);
    push_metadata(&mut form, "payment_intent_data[metadata]", &params.metadata);

    let session: Session =
        provider::send(Provider::Stripe, request(config)?.post("/checkout/sessions").form(form)).await?;

    Ok(CheckoutSession {
        id: session.id,
        url: session.url.unwrap_or_default(),
        subscription: None,
    })
}

/// `POST /v1/billing_portal/sessions`, returning the portal's URL.
pub(crate) async fn portal_url(
    config: &BillingConfig,
    customer: &str,
    return_url: Option<&str>,
) -> laravel::Result<String> {
    let mut form = Form::new();
    push(&mut form, "customer", customer);
    if let Some(return_url) = return_url {
        push(&mut form, "return_url", return_url);
    }

    #[derive(Deserialize)]
    struct Portal {
        url: String,
    }
    let portal: Portal = provider::send(
        Provider::Stripe,
        request(config)?.post("/billing_portal/sessions").form(form),
    )
    .await?;

    Ok(portal.url)
}

/// The part of Stripe's subscription object the package reads. `current_period_end` moved from
/// the subscription to its items in API version 2025-03-31.basil, so both are read.
#[derive(Debug, Deserialize)]
struct StripeSubscription {
    id: String,
    #[serde(default)]
    customer: Option<String>,
    #[serde(default)]
    status: String,
    #[serde(default)]
    cancel_at_period_end: bool,
    #[serde(default)]
    cancel_at: Option<i64>,
    #[serde(default)]
    canceled_at: Option<i64>,
    #[serde(default)]
    ended_at: Option<i64>,
    #[serde(default)]
    current_period_end: Option<i64>,
    #[serde(default)]
    trial_end: Option<i64>,
    #[serde(default, deserialize_with = "metadata")]
    metadata: BTreeMap<String, String>,
    #[serde(default)]
    items: Items,
}

#[derive(Debug, Default, Deserialize)]
struct Items {
    #[serde(default)]
    data: Vec<Item>,
}

#[derive(Debug, Deserialize)]
struct Item {
    id: String,
    #[serde(default)]
    quantity: Option<i64>,
    #[serde(default)]
    current_period_end: Option<i64>,
    price: Price,
}

#[derive(Debug, Deserialize)]
struct Price {
    id: String,
}

impl StripeSubscription {
    fn remote(self) -> RemoteSubscription {
        let item = self.items.data.into_iter().next();
        let period_end = self
            .current_period_end
            .or_else(|| item.as_ref().and_then(|item| item.current_period_end));
        let ends_at = if self.status == status::CANCELED || self.status == status::INCOMPLETE_EXPIRED {
            unix(self.ended_at).or_else(|| unix(self.canceled_at))
        } else if self.cancel_at_period_end {
            unix(period_end)
        } else {
            unix(self.cancel_at)
        };

        RemoteSubscription {
            provider: Provider::Stripe,
            id: self.id,
            customer_id: self.customer,
            plan: item.as_ref().map(|item| item.price.id.clone()).unwrap_or_default(),
            quantity: item.as_ref().and_then(|item| item.quantity).unwrap_or(1).max(1),
            status: self.status.clone(),
            provider_status: self.status,
            trial_ends_at: unix(self.trial_end),
            ends_at,
            ends_at_unknown: false,
            item_id: item.map(|item| item.id),
            metadata: self.metadata,
        }
    }
}

async fn call(request: PendingRequest) -> laravel::Result<RemoteSubscription> {
    let subscription: StripeSubscription = provider::send(Provider::Stripe, request).await?;

    Ok(subscription.remote())
}

/// `GET /v1/subscriptions/{id}`.
pub(crate) async fn subscription(config: &BillingConfig, id: &str) -> laravel::Result<RemoteSubscription> {
    call(request(config)?.get("/subscriptions/{id}").url_parameters([("id", id)])).await
}

/// `POST /v1/subscriptions/{id}` with `cancel_at_period_end`.
pub(crate) async fn set_cancel_at_period_end(
    config: &BillingConfig,
    id: &str,
    cancel: bool,
) -> laravel::Result<RemoteSubscription> {
    call(
        request(config)?
            .post("/subscriptions/{id}")
            .url_parameters([("id", id)])
            .form([("cancel_at_period_end", if cancel { "true" } else { "false" })]),
    )
    .await
}

/// `DELETE /v1/subscriptions/{id}`.
pub(crate) async fn cancel_now(config: &BillingConfig, id: &str) -> laravel::Result<RemoteSubscription> {
    call(
        request(config)?
            .delete("/subscriptions/{id}")
            .url_parameters([("id", id)]),
    )
    .await
}

/// Replaces the price of the subscription's first item: `POST /v1/subscriptions/{id}` with
/// `items[0][id]`, `items[0][price]`, and `proration_behavior`.
pub(crate) async fn swap(
    config: &BillingConfig,
    id: &str,
    plan: &str,
    prorate: bool,
) -> laravel::Result<RemoteSubscription> {
    let current = subscription(config, id).await?;
    let mut form = Form::new();
    if let Some(item) = &current.item_id {
        push(&mut form, "items[0][id]", item.clone());
    }
    push(&mut form, "items[0][price]", plan);
    push(&mut form, "items[0][quantity]", current.quantity.max(1).to_string());
    push(
        &mut form,
        "proration_behavior",
        if prorate { "create_prorations" } else { "none" },
    );

    call(
        request(config)?
            .post("/subscriptions/{id}")
            .url_parameters([("id", id)])
            .form(form),
    )
    .await
}

/// The `v1` signature Stripe sends for `body` at `timestamp`: the hex HMAC-SHA256 of
/// `"{timestamp}.{body}"` with the endpoint's signing secret.
///
/// ```
/// let signature = crenspire_billing::stripe_signature("whsec_test", 1_700_000_000, b"{}");
/// assert_eq!(signature.len(), 64);
/// ```
#[must_use]
pub fn stripe_signature(secret: &str, timestamp: i64, body: &[u8]) -> String {
    let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()) else {
        return String::new();
    };
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);

    hex::encode(&mac.finalize().into_bytes()[..])
}

/// Checks the `Stripe-Signature` header (`t=...,v1=...`) against the raw body and the clock.
pub(crate) fn verify(config: &BillingConfig, header: Option<&str>, body: &[u8]) -> laravel::Result<()> {
    let secret = setting(
        config.stripe_webhook_secret.as_ref(),
        Provider::Stripe,
        "STRIPE_WEBHOOK_SECRET",
    )?;
    let mut timestamp = None;
    let mut signatures = Vec::new();
    for part in header.unwrap_or_default().split(',') {
        match part.trim().split_once('=') {
            Some(("t", value)) => timestamp = value.parse::<i64>().ok(),
            Some(("v1", value)) => signatures.push(value.to_owned()),
            _ => {}
        }
    }
    let Some(timestamp) = timestamp.filter(|_| !signatures.is_empty()) else {
        return Err(BillingError::InvalidSignature.into());
    };
    let age = laravel::now().timestamp().as_second().abs_diff(timestamp);
    if age > config.stripe_webhook_tolerance {
        return Err(BillingError::InvalidSignature.into());
    }

    let expected = stripe_signature(secret, timestamp, body);
    if signatures
        .iter()
        .any(|signature| bool::from(signature.as_bytes().ct_eq(expected.as_bytes())))
    {
        Ok(())
    } else {
        Err(BillingError::InvalidSignature.into())
    }
}

/// Reads a Stripe event: `customer.subscription.*` carries a subscription,
/// `checkout.session.completed` names one to fetch or reports a one-off payment, and
/// `invoice.payment_succeeded` / `invoice.payment_failed` report payments.
pub(crate) fn parse(body: &[u8]) -> Result<WebhookEvent, BillingError> {
    let payload: serde_json::Value = serde_json::from_slice(body).map_err(|_| BillingError::InvalidPayload)?;
    let id = payload["id"]
        .as_str()
        .filter(|id| !id.is_empty())
        .ok_or(BillingError::InvalidPayload)?;
    let kind = payload["type"].as_str().unwrap_or_default().to_owned();
    let object = payload["data"]["object"].clone();
    let mut event = WebhookEvent {
        provider: Provider::Stripe,
        id: id.to_owned(),
        r#type: kind.clone(),
        subscription: None,
        fetch_subscription: None,
        payment: None,
        payment_failed: false,
        payload: payload.clone(),
    };
    let text = |value: &serde_json::Value| value.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let metadata_of = |value: &serde_json::Value| metadata(value.clone()).unwrap_or_default();

    if kind.starts_with("customer.subscription.") {
        let subscription: StripeSubscription =
            serde_json::from_value(object).map_err(|_| BillingError::InvalidPayload)?;
        event.subscription = Some(subscription.remote());
    } else if matches!(
        kind.as_str(),
        "checkout.session.completed"
            | "checkout.session.async_payment_succeeded"
            | "checkout.session.async_payment_failed"
    ) {
        let mode = object["mode"].as_str().unwrap_or_default();
        let failed = kind == "checkout.session.async_payment_failed";
        if mode == "subscription" {
            event.fetch_subscription = text(&object["subscription"]);
        } else if mode == "payment" && (failed || object["payment_status"] == "paid") {
            event.payment = Some(Payment {
                provider: Provider::Stripe,
                id: text(&object["payment_intent"])
                    .or_else(|| text(&object["id"]))
                    .unwrap_or_default(),
                customer_id: text(&object["customer"]),
                subscription_id: None,
                amount: object["amount_total"].as_i64().unwrap_or_default(),
                currency: object["currency"].as_str().unwrap_or_default().to_ascii_lowercase(),
                metadata: metadata_of(&object["metadata"]),
            });
            event.payment_failed = failed;
        }
    } else if kind == "invoice.payment_succeeded" || kind == "invoice.payment_failed" {
        let failed = kind == "invoice.payment_failed";
        let subscription =
            text(&object["subscription"]).or_else(|| text(&object["parent"]["subscription_details"]["subscription"]));
        let amount = if failed {
            &object["amount_due"]
        } else {
            &object["amount_paid"]
        };
        event.payment = Some(Payment {
            provider: Provider::Stripe,
            id: text(&object["id"]).unwrap_or_default(),
            customer_id: text(&object["customer"]),
            subscription_id: subscription,
            amount: amount.as_i64().unwrap_or_default(),
            currency: object["currency"].as_str().unwrap_or_default().to_ascii_lowercase(),
            metadata: metadata_of(&object["metadata"]),
        });
        event.payment_failed = failed;
    }

    Ok(event)
}
