//! The webhook routes, and handling a verified webhook once.

use laravel::db::{self, Values};
use laravel::event::dispatch;
use laravel::http::{IntoResponse, Json, Request, Response};

use crate::billable::config;
use crate::config::BillingConfig;
use crate::events::{PaymentFailed, PaymentSucceeded, WebhookHandled};
use crate::models::WEBHOOK_EVENTS;
use crate::provider::{self, WebhookEvent};
use crate::sync::{owner_of, sync};
use crate::{razorpay, stripe};

/// The path of Stripe's webhooks.
pub const STRIPE_WEBHOOK_PATH: &str = "/billing/stripe/webhook";
/// The path of Razorpay's webhooks.
pub const RAZORPAY_WEBHOOK_PATH: &str = "/billing/razorpay/webhook";

fn body(request: &Request) -> Vec<u8> {
    request.content().map(|bytes| bytes.to_vec()).unwrap_or_default()
}

fn received() -> Response {
    Json(serde_json::json!({ "received": true })).into_response()
}

/// `POST /billing/stripe/webhook`: verifies the `Stripe-Signature` against the raw body, then
/// [handles](handle_webhook) the event. Registered without a session or CSRF check.
///
/// # Errors
///
/// Fails with a `400` for a bad signature or body, and with the handling's error otherwise, so
/// Stripe retries the webhook.
pub async fn stripe_webhook(request: Request) -> laravel::Result<Response> {
    let config = config();
    let body = body(&request);
    stripe::verify(&config, request.header("stripe-signature"), &body)?;
    handle_webhook(stripe::parse(&body)?).await?;

    Ok(received())
}

/// `POST /billing/razorpay/webhook`: verifies the `X-Razorpay-Signature` against the raw body,
/// then [handles](handle_webhook) the event.
///
/// # Errors
///
/// Fails with a `400` for a bad signature or body, and with the handling's error otherwise, so
/// Razorpay retries the webhook.
pub async fn razorpay_webhook(request: Request) -> laravel::Result<Response> {
    let config = config();
    let body = body(&request);
    razorpay::verify(&config, request.header("x-razorpay-signature"), &body)?;
    handle_webhook(razorpay::parse(request.header("x-razorpay-event-id"), &body)?).await?;

    Ok(received())
}

/// Acts on a verified webhook once: records its ID in `billing_webhook_events`, syncs the
/// subscription it carries or names, dispatches [`PaymentSucceeded`] or [`PaymentFailed`] for a
/// payment, then dispatches [`WebhookHandled`]. A webhook whose ID was handled before is skipped.
/// Everything runs in one transaction, so a failure leaves the webhook to be handled again when
/// the provider retries it.
///
/// # Errors
///
/// Fails when fetching the subscription or a query fails.
pub async fn handle_webhook(event: WebhookEvent) -> laravel::Result<()> {
    let config = config();
    db::transaction(async move |_tx| handle(&config, event).await).await
}

async fn handle(config: &BillingConfig, mut event: WebhookEvent) -> laravel::Result<()> {
    let inserted = db::table(WEBHOOK_EVENTS)
        .insert_or_ignore(
            Values::new()
                .set("provider", event.provider.as_str())
                .set("event_id", event.id.clone())
                .set("type", event.r#type.clone())
                .set("created_at", laravel::now().timestamp()),
        )
        .await?;
    if inserted == 0 {
        return Ok(());
    }

    if let Some(id) = event.fetch_subscription.clone() {
        event.subscription = Some(provider::fetch(config, event.provider, &id).await?);
    }
    if let Some(remote) = event.subscription.clone() {
        let id = remote.id.clone();
        if sync(config, remote, None, None).await?.is_none() {
            tracing::info!(
                provider = event.provider.as_str(),
                subscription = id.as_str(),
                "billing: skipped a webhook's subscription that belongs to no known billable"
            );
        }
    }
    if let Some(payment) = event.payment.clone() {
        let billable = owner_of(
            payment.provider,
            &payment.metadata,
            payment.customer_id.as_deref(),
            payment.subscription_id.as_deref(),
        )
        .await?;
        if event.payment_failed {
            dispatch(PaymentFailed { payment, billable }).await?;
        } else {
            dispatch(PaymentSucceeded { payment, billable }).await?;
        }
    }

    dispatch(WebhookHandled { event }).await
}
