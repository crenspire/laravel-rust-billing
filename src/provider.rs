//! The provider-neutral shapes of the providers' objects, and the calls that pick a provider.

use std::collections::BTreeMap;

use laravel::http::client::{PendingRequest, Response};
use laravel::time::Timestamp;
use serde::de::DeserializeOwned;

use crate::config::{BillingConfig, Provider};
use crate::error::BillingError;
use crate::{razorpay, stripe};

/// A subscription as the provider reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSubscription {
    /// The provider.
    pub provider: Provider,
    /// The provider's ID.
    pub id: String,
    /// The provider's customer, if it says.
    pub customer_id: Option<String>,
    /// The Stripe price ID or Razorpay plan ID.
    pub plan: String,
    /// The number of seats.
    pub quantity: i64,
    /// One of the [`status`](crate::status) constants.
    pub status: String,
    /// The status in the provider's own words.
    pub provider_status: String,
    /// When the trial ends.
    pub trial_ends_at: Option<Timestamp>,
    /// When a cancelled subscription ends (or ended).
    pub ends_at: Option<Timestamp>,
    /// Whether a `None` [`ends_at`](Self::ends_at) doesn't mean "not cancelled", because the
    /// provider doesn't show a cancellation scheduled for the end of the period (Razorpay).
    /// Syncing then keeps the stored `ends_at`.
    pub ends_at_unknown: bool,
    /// The Stripe subscription item that holds the plan.
    pub item_id: Option<String>,
    /// Stripe metadata or Razorpay notes.
    pub metadata: BTreeMap<String, String>,
}

/// A hosted checkout to send the customer to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckoutSession {
    /// The provider's ID of the checkout: a Stripe Checkout Session, Razorpay subscription, or
    /// Razorpay payment link.
    pub id: String,
    /// Where to redirect the customer.
    pub url: String,
    /// The subscription Razorpay created with the checkout.
    pub subscription: Option<RemoteSubscription>,
}

/// A payment that a webhook reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payment {
    /// The provider.
    pub provider: Provider,
    /// The provider's ID of the payment (payment intent, invoice, or payment).
    pub id: String,
    /// The provider's customer, if known.
    pub customer_id: Option<String>,
    /// The subscription the payment renews, if any.
    pub subscription_id: Option<String>,
    /// The amount in the currency's smallest unit.
    pub amount: i64,
    /// The lowercase ISO currency code.
    pub currency: String,
    /// Stripe metadata or Razorpay notes.
    pub metadata: BTreeMap<String, String>,
}

/// A verified webhook, read into what the package acts on.
#[derive(Debug, Clone, PartialEq)]
pub struct WebhookEvent {
    /// The provider.
    pub provider: Provider,
    /// Identifies the event, so a retried webhook is handled once.
    pub id: String,
    /// The provider's event type, such as `customer.subscription.updated`.
    pub r#type: String,
    /// The subscription the event carries.
    pub subscription: Option<RemoteSubscription>,
    /// A subscription to fetch and sync, such as the one a completed Stripe checkout created.
    pub fetch_subscription: Option<String>,
    /// The payment the event reports.
    pub payment: Option<Payment>,
    /// Whether [`payment`](Self::payment) failed.
    pub payment_failed: bool,
    /// The decoded body.
    pub payload: serde_json::Value,
}

/// The details of a new customer.
#[derive(Debug, Clone, Default)]
pub(crate) struct CustomerParams {
    pub email: Option<String>,
    pub name: Option<String>,
    pub metadata: BTreeMap<String, String>,
}

/// A subscription checkout.
#[derive(Debug, Clone, Default)]
pub(crate) struct SubscriptionParams {
    pub customer_id: Option<String>,
    pub plan: String,
    pub quantity: i64,
    pub trial_days: u32,
    pub total_count: u32,
    pub success_url: Option<String>,
    pub cancel_url: Option<String>,
    pub metadata: BTreeMap<String, String>,
}

/// A one-off payment checkout.
#[derive(Debug, Clone, Default)]
pub(crate) struct PaymentParams {
    pub customer_id: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
    pub amount: i64,
    pub currency: String,
    pub description: String,
    pub price: Option<String>,
    pub quantity: i64,
    pub success_url: Option<String>,
    pub cancel_url: Option<String>,
    pub metadata: BTreeMap<String, String>,
}

pub(crate) async fn create_customer(
    config: &BillingConfig,
    provider: Provider,
    params: CustomerParams,
) -> laravel::Result<String> {
    match provider {
        Provider::Stripe => stripe::create_customer(config, params).await,
        Provider::Razorpay => razorpay::create_customer(config, params).await,
    }
}

pub(crate) async fn subscription_checkout(
    config: &BillingConfig,
    provider: Provider,
    params: SubscriptionParams,
) -> laravel::Result<CheckoutSession> {
    match provider {
        Provider::Stripe => stripe::subscription_checkout(config, params).await,
        Provider::Razorpay => razorpay::subscription_checkout(config, params).await,
    }
}

pub(crate) async fn payment_checkout(
    config: &BillingConfig,
    provider: Provider,
    params: PaymentParams,
) -> laravel::Result<CheckoutSession> {
    match provider {
        Provider::Stripe => stripe::payment_checkout(config, params).await,
        Provider::Razorpay => razorpay::payment_checkout(config, params).await,
    }
}

pub(crate) async fn fetch(config: &BillingConfig, provider: Provider, id: &str) -> laravel::Result<RemoteSubscription> {
    match provider {
        Provider::Stripe => stripe::subscription(config, id).await,
        Provider::Razorpay => razorpay::subscription(config, id).await,
    }
}

pub(crate) async fn cancel_at_period_end(
    config: &BillingConfig,
    provider: Provider,
    id: &str,
) -> laravel::Result<RemoteSubscription> {
    match provider {
        Provider::Stripe => stripe::set_cancel_at_period_end(config, id, true).await,
        Provider::Razorpay => razorpay::cancel(config, id, true).await,
    }
}

pub(crate) async fn cancel_now(
    config: &BillingConfig,
    provider: Provider,
    id: &str,
) -> laravel::Result<RemoteSubscription> {
    match provider {
        Provider::Stripe => stripe::cancel_now(config, id).await,
        Provider::Razorpay => razorpay::cancel(config, id, false).await,
    }
}

pub(crate) async fn resume(
    config: &BillingConfig,
    provider: Provider,
    id: &str,
) -> laravel::Result<RemoteSubscription> {
    match provider {
        Provider::Stripe => stripe::set_cancel_at_period_end(config, id, false).await,
        Provider::Razorpay => Err(BillingError::Unsupported {
            provider,
            operation: "resuming a cancelled subscription",
        }
        .into()),
    }
}

pub(crate) async fn swap(
    config: &BillingConfig,
    provider: Provider,
    id: &str,
    plan: &str,
    prorate: bool,
) -> laravel::Result<RemoteSubscription> {
    match provider {
        Provider::Stripe => stripe::swap(config, id, plan, prorate).await,
        Provider::Razorpay => Err(BillingError::Unsupported {
            provider,
            operation: "swapping plans",
        }
        .into()),
    }
}

/// Sends `request` and decodes its JSON answer, turning an error status into
/// [`BillingError::Provider`].
pub(crate) async fn send<T: DeserializeOwned>(provider: Provider, request: PendingRequest) -> laravel::Result<T> {
    let response = request.send().await?;
    if !response.successful() {
        return Err(provider_error(provider, &response).into());
    }

    Ok(response.json::<T>()?)
}

/// Reads a provider's error body: Stripe answers `{"error": {"type", "code", "message"}}` and
/// Razorpay `{"error": {"code", "description"}}`.
fn provider_error(provider: Provider, response: &Response) -> BillingError {
    let body = response.json::<serde_json::Value>().unwrap_or_default();
    let error = &body["error"];
    let text = |key: &str| error[key].as_str().unwrap_or_default().to_owned();
    let code = [text("code"), text("type")]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut message = text("message");
    if message.is_empty() {
        message = text("description");
    }

    BillingError::Provider {
        provider,
        status: response.status().as_u16(),
        code,
        message,
    }
}

/// A timestamp from Unix seconds; `None` for zero or out-of-range values.
pub(crate) fn unix(seconds: Option<i64>) -> Option<Timestamp> {
    seconds.filter(|s| *s != 0).and_then(|s| Timestamp::from_second(s).ok())
}

/// A required setting, or [`BillingError::NotConfigured`].
pub(crate) fn setting<'a>(
    value: Option<&'a String>,
    provider: Provider,
    name: &'static str,
) -> Result<&'a str, BillingError> {
    value
        .map(String::as_str)
        .filter(|v| !v.is_empty())
        .ok_or(BillingError::NotConfigured {
            provider,
            setting: name,
        })
}

/// Deserializes Stripe metadata or Razorpay notes: an object of strings, or Razorpay's empty
/// array, or `null`.
pub(crate) fn metadata<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<String, String>, D::Error> {
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    let serde_json::Value::Object(map) = value else {
        return Ok(BTreeMap::new());
    };

    Ok(map
        .into_iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| match value {
            serde_json::Value::String(text) => (key, text),
            other => (key, other.to_string()),
        })
        .collect())
}
