//! Subscriptions and one-off payments for [Laravel Rust](https://github.com/laravel/rust-framework),
//! in the spirit of Laravel Cashier, with Stripe and Razorpay behind one provider-neutral API.
//!
//! Register the provider, make your user [`Billable`], send it to the provider's hosted
//! checkout, and check its subscription anywhere:
//!
//! ```no_run
//! use crenspire_billing::{BillingServiceProvider, CheckoutOptions};
//! # use laravel::model::model;
//! # #[model] pub struct User { pub id: i64, pub email: String }
//!
//! impl crenspire_billing::Billable for User {
//!     fn billing_email(&self) -> Option<String> {
//!         Some(self.email.clone())
//!     }
//! }
//!
//! laravel::Application::configure().with_providers(|providers| {
//!     providers.add(BillingServiceProvider);
//! });
//!
//! # async fn example(user: User) -> laravel::Result<()> {
//! let checkout = crenspire_billing::checkout(&user, "price_monthly", CheckoutOptions::default()).await?;
//! // Redirect to checkout.url...
//!
//! let subscribed = crenspire_billing::subscribed(&user, "default", &[]).await?;
//! # Ok(()) }
//! ```
//!
//! The provider registers `POST /billing/stripe/webhook` and `POST /billing/razorpay/webhook`
//! (without a session or CSRF check), which verify each webhook's signature, keep the
//! `billing_subscriptions` table in step with the provider, and dispatch events such as
//! [`SubscriptionCreated`] and [`PaymentSucceeded`].
//!
//! # Configuration
//!
//! [`BillingConfig`] reads these variables, the same as the Go package's:
//!
//! | Variable | Default | Meaning |
//! | --- | --- | --- |
//! | `BILLING_PROVIDER` | `stripe` | `stripe` or `razorpay`. |
//! | `BILLING_CURRENCY` | `usd` / `inr` | Currency of one-off charges. |
//! | `BILLING_KEY_TYPE` | `int` | Type of `billable_id`: `int`, `uuid`, or `string`. |
//! | `BILLING_WEBHOOKS` | `true` | Register the webhook routes. |
//! | `STRIPE_KEY`, `STRIPE_SECRET`, `STRIPE_WEBHOOK_SECRET` | none | Stripe's keys. |
//! | `STRIPE_WEBHOOK_TOLERANCE` | `300` | Seconds a webhook's timestamp may be off. |
//! | `STRIPE_API_VERSION` | account default | Pins `Stripe-Version`. |
//! | `RAZORPAY_KEY_ID`, `RAZORPAY_KEY_SECRET`, `RAZORPAY_WEBHOOK_SECRET` | none | Razorpay's keys. |
//! | `RAZORPAY_TOTAL_COUNT` | `120` | Cycles of a new Razorpay subscription. |
//!
//! Several provider API fields were written from memory: see the README's "Provider fields to
//! verify" before taking real payments. The package targets Laravel Rust 0.3, which is in beta,
//! and may need changes when the framework releases breaking changes.

#![warn(missing_docs)]

mod billable;
mod config;
mod error;
mod events;
mod middleware;
mod models;
mod provider;
mod razorpay;
mod stripe;
mod sync;
mod webhooks;

use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

pub use self::billable::{
    Billable, ChargeOptions, CheckoutOptions, CustomerOptions, cancel, cancel_now, charge, checkout, create_customer,
    customer_of, find_subscription, on_grace_period, on_trial, portal_url, resume, subscribed, subscription,
    subscriptions, swap, sync_subscription,
};
pub use self::config::{BillingConfig, KeyType, Provider, RAZORPAY_API, STRIPE_API, UnknownKeyType, UnknownProvider};
pub use self::error::BillingError;
pub use self::events::{
    PaymentFailed, PaymentSucceeded, SubscriptionCancelled, SubscriptionCreated, SubscriptionUpdated, WebhookHandled,
};
pub use self::middleware::RequireSubscription;
pub use self::models::{
    BillableRef, CUSTOMERS, Customer, DEFAULT_TYPE, SUBSCRIPTIONS, Subscription, WEBHOOK_EVENTS, status,
};
pub use self::provider::{CheckoutSession, Payment, RemoteSubscription, WebhookEvent};
pub use self::razorpay::razorpay_signature;
pub use self::stripe::stripe_signature;
pub use self::sync::{METADATA_BILLABLE_ID, METADATA_BILLABLE_TYPE, METADATA_SUBSCRIPTION_TYPE};
pub use self::webhooks::{
    RAZORPAY_WEBHOOK_PATH, STRIPE_WEBHOOK_PATH, handle_webhook, razorpay_webhook, stripe_webhook,
};

laravel::db::migrations!(fn migrations = "database/migrations");

/// The package's service provider. Register it in `src/app.rs` with `with_providers`.
///
/// It reads [`BillingConfig`], adds the migration of the package's three tables and the webhook
/// routes, and refuses to boot with a setting that can't work, such as a publishable key in
/// `STRIPE_SECRET`. Missing keys don't stop the application, so commands run on a fresh clone; a
/// call that needs a missing key fails with [`BillingError::NotConfigured`].
#[derive(Debug, Clone, Copy, Default)]
pub struct BillingServiceProvider;

impl ServiceProvider for BillingServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        let webhooks = app.config().section::<BillingConfig>().webhooks;
        if webhooks {
            app.routing().routes(|route| {
                route.post(STRIPE_WEBHOOK_PATH, stripe_webhook);
                route.post(RAZORPAY_WEBHOOK_PATH, razorpay_webhook);
            });
        }
        app.migrations().add(migrations());
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let problems = app.config().section::<BillingConfig>().problems();
        if problems.is_empty() {
            return Ok(());
        }

        Err(laravel::abort_with(500, format!("billing: {}", problems.join("; "))))
    }
}
