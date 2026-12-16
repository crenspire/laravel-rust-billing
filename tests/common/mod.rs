//! The test application: a billable `User`, an in-memory SQLite database, the package's
//! migration, and routes behind the subscription middleware.

#![allow(dead_code, reason = "each test crate uses a part of the helpers")]

use crenspire_billing::{
    Billable, BillingServiceProvider, Provider, RAZORPAY_WEBHOOK_PATH, RequireSubscription, STRIPE_WEBHOOK_PATH,
    SUBSCRIPTIONS, razorpay_signature, status, stripe_signature,
};
use laravel::auth::{Authenticatable, RememberToken};
use laravel::db::{self, Values};
use laravel::foundation::ApplicationBuilder;
use laravel::hash::PasswordHash;
use laravel::model::{self, create, model};
use laravel::testing::TestResponse;
use laravel::testing::prelude::*;
use laravel::time::Timestamp;

laravel::db::migrations!(pub fn migrations = "tests/migrations");

pub const STRIPE_SECRET: &str = "sk_test_123";
pub const STRIPE_WEBHOOK_SECRET: &str = "whsec_test_123";
pub const RAZORPAY_KEY_ID: &str = "rzp_test_key";
pub const RAZORPAY_KEY_SECRET: &str = "rzp_test_secret";
pub const RAZORPAY_WEBHOOK_SECRET: &str = "rzp_webhook_secret";

#[model]
#[derive(Authenticatable)]
pub struct User {
    pub id: u64,
    pub name: String,
    pub email: String,
    #[serde(skip)]
    pub password: PasswordHash,
    #[serde(skip)]
    pub remember_token: Option<RememberToken>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

impl Billable for User {
    fn billing_email(&self) -> Option<String> {
        Some(self.email.clone())
    }

    fn billing_name(&self) -> Option<String> {
        Some(self.name.clone())
    }
}

async fn ok() -> &'static str {
    "ok"
}

pub fn configure_for(provider: Provider) -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("BILLING_PROVIDER", provider.as_str()),
            ("STRIPE_SECRET", STRIPE_SECRET),
            ("STRIPE_WEBHOOK_SECRET", STRIPE_WEBHOOK_SECRET),
            ("RAZORPAY_KEY_ID", RAZORPAY_KEY_ID),
            ("RAZORPAY_KEY_SECRET", RAZORPAY_KEY_SECRET),
            ("RAZORPAY_WEBHOOK_SECRET", RAZORPAY_WEBHOOK_SECRET),
        ])
        .with_providers(|providers| {
            providers.add(BillingServiceProvider);
        })
        .with_migrations(migrations())
        .with_auth(|auth, _| {
            auth.session::<model::Users<User>>();
        })
        .with_routing(|routing, _| {
            routing.web(|route| {
                route
                    .get("/dashboard", ok)
                    .middleware(RequireSubscription::<User>::new().redirect_to("/pricing"));
                route
                    .get("/pro", ok)
                    .middleware(RequireSubscription::<User>::new().plans(["price_pro"]));
            });
        })
        .refresh_database()
}

pub fn configure() -> ApplicationBuilder {
    configure_for(Provider::Stripe)
}

pub fn create() -> Application {
    configure().create()
}

pub fn create_razorpay() -> Application {
    configure_for(Provider::Razorpay).create()
}

/// Creates a user named `name`.
pub async fn user(name: &str) -> laravel::Result<User> {
    create!(User {
        name,
        email: format!("{name}@example.com"),
        password: "password",
    })
    .await
}

/// Stores a subscription for `user` directly, as a webhook would have, changed by `change`.
pub async fn insert_subscription(
    user: &User,
    provider: Provider,
    id: &str,
    change: impl FnOnce(Values) -> Values,
) -> laravel::Result<()> {
    let now = laravel::now().timestamp();
    let values = Values::new()
        .set("billable_type", "user")
        .set("billable_id", i64::try_from(user.id).unwrap_or_default())
        .set("provider", provider.as_str())
        .set("type", "default")
        .set("provider_subscription_id", id.to_owned())
        .set("provider_plan_id", "price_monthly")
        .set("status", status::ACTIVE)
        .set("quantity", 1_i64)
        .set("trial_ends_at", None::<Timestamp>)
        .set("ends_at", None::<Timestamp>)
        .set("created_at", now)
        .set("updated_at", now);
    db::table(SUBSCRIPTIONS).insert(change(values)).await?;

    Ok(())
}

/// Stores a customer for `user` directly.
pub async fn insert_customer(user: &User, provider: Provider, id: &str) -> laravel::Result<()> {
    let now = laravel::now().timestamp();
    db::table(crenspire_billing::CUSTOMERS)
        .insert(
            Values::new()
                .set("billable_type", "user")
                .set("billable_id", i64::try_from(user.id).unwrap_or_default())
                .set("provider", provider.as_str())
                .set("provider_customer_id", id.to_owned())
                .set("email", user.email.clone())
                .set("created_at", now)
                .set("updated_at", now),
        )
        .await?;

    Ok(())
}

/// Seconds since the epoch, on the application's clock.
pub fn now() -> i64 {
    laravel::now().timestamp().as_second()
}

/// A Stripe subscription object as the API returns it, with `extra` merged in.
pub fn stripe_subscription(
    id: &str,
    status: &str,
    price: &str,
    period_end: i64,
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut subscription = serde_json::json!({
        "id": id,
        "object": "subscription",
        "customer": "cus_123",
        "status": status,
        "cancel_at_period_end": false,
        "cancel_at": null,
        "canceled_at": null,
        "ended_at": null,
        "trial_end": null,
        "metadata": {},
        "items": { "object": "list", "data": [{
            "id": "si_123",
            "quantity": 1,
            "current_period_end": period_end,
            "price": { "id": price },
        }]},
    });
    merge(&mut subscription, extra);
    subscription
}

/// A Razorpay subscription entity, with `extra` merged in.
pub fn razorpay_subscription(id: &str, status: &str, extra: serde_json::Value) -> serde_json::Value {
    let mut subscription = serde_json::json!({
        "id": id,
        "entity": "subscription",
        "plan_id": "plan_monthly",
        "customer_id": null,
        "status": status,
        "quantity": 1,
        "start_at": null,
        "current_end": null,
        "ended_at": null,
        "end_at": null,
        "short_url": format!("https://rzp.io/i/{id}"),
        "notes": [],
    });
    merge(&mut subscription, extra);
    subscription
}

fn merge(target: &mut serde_json::Value, extra: serde_json::Value) {
    if let (Some(target), serde_json::Value::Object(extra)) = (target.as_object_mut(), extra) {
        target.extend(extra);
    }
}

/// Posts `event` to the Stripe webhook route, signed now.
pub async fn post_stripe(app: &Application, event: &serde_json::Value) -> TestResponse {
    let body = event.to_string();
    let timestamp = now();
    let signature = stripe_signature(STRIPE_WEBHOOK_SECRET, timestamp, body.as_bytes());

    app.post(STRIPE_WEBHOOK_PATH)
        .header("content-type", "application/json")
        .header("stripe-signature", format!("t={timestamp},v1={signature}"))
        .body(body)
        .await
}

/// Posts `event` to the Razorpay webhook route, signed, with `id` as its event ID.
pub async fn post_razorpay(app: &Application, id: &str, event: &serde_json::Value) -> TestResponse {
    let body = event.to_string();
    let signature = razorpay_signature(RAZORPAY_WEBHOOK_SECRET, body.as_bytes());

    app.post(RAZORPAY_WEBHOOK_PATH)
        .header("content-type", "application/json")
        .header("x-razorpay-signature", signature)
        .header("x-razorpay-event-id", id)
        .body(body)
        .await
}
