mod common;

use common::{insert_subscription, user};
use crenspire_billing::{BillingConfig, BillingError, KeyType, Provider, Subscription, status};
use laravel::db::Values;
use laravel::testing::prelude::*;
use laravel::time::{Timestamp, ToSpan};

fn subscription(status: &str, trial_ends_at: Option<Timestamp>, ends_at: Option<Timestamp>) -> Subscription {
    Subscription {
        id: 1,
        billable_type: "user".into(),
        billable_id: "1".into(),
        provider: "stripe".into(),
        r#type: "default".into(),
        provider_subscription_id: "sub_1".into(),
        provider_plan_id: "price_monthly".into(),
        status: status.into(),
        quantity: 1,
        trial_ends_at,
        ends_at,
        created_at: None,
        updated_at: None,
    }
}

fn at(offset_seconds: i64) -> Timestamp {
    Timestamp::from_second(laravel::now().timestamp().as_second() + offset_seconds).expect("in range")
}

#[laravel::test(app = common::create)]
async fn the_defaults_boot(app: Application) {
    app.boot().await.expect("the defaults are valid");

    let config = app.config().section::<BillingConfig>().clone();
    assert_eq!(config.provider, Provider::Stripe);
    assert_eq!(config.key_type, KeyType::Int);
    assert_eq!(config.currency(), "usd");
    assert!(config.webhooks);
}

#[laravel::test(app = common::create_razorpay)]
async fn razorpay_defaults_to_rupees(app: Application) {
    assert_eq!(app.config().section::<BillingConfig>().currency(), "inr");
}

#[laravel::test]
fn an_unknown_provider_stops_the_application_from_starting() {
    let error = common::configure()
        .with_env("BILLING_PROVIDER", "paypal")
        .try_create()
        .err()
        .expect("starting should fail")
        .to_string();

    assert!(error.contains("BILLING_PROVIDER"), "{error}");
}

#[laravel::test]
async fn a_publishable_secret_stops_the_application_from_booting() {
    let error = common::configure()
        .with_env("STRIPE_SECRET", "pk_test_123")
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string();

    assert!(error.contains("publishable"), "{error}");
}

#[laravel::test]
async fn a_bad_currency_stops_the_application_from_booting() {
    let error = common::configure()
        .with_env("BILLING_CURRENCY", "dollars")
        .create()
        .boot()
        .await
        .expect_err("booting should fail")
        .to_string();

    assert!(error.contains("BILLING_CURRENCY"), "{error}");
}

#[laravel::test(app = common::create)]
async fn subscription_states(_app: Application) {
    let future = at(86_400);
    let past = at(-86_400);

    let active = subscription(status::ACTIVE, None, None);
    assert!(active.valid() && active.active() && active.recurring() && !active.canceled());

    let trial = subscription(status::TRIALING, Some(future), None);
    assert!(trial.on_trial() && trial.valid() && !trial.recurring());

    let grace = subscription(status::ACTIVE, None, Some(future));
    assert!(grace.on_grace_period() && grace.valid() && grace.canceled() && !grace.ended());

    let ended = subscription(status::CANCELED, None, Some(past));
    assert!(!ended.valid() && ended.ended());

    let past_due = subscription(status::PAST_DUE, None, None);
    assert!(!past_due.valid() && past_due.past_due());

    assert!(!subscription(status::INCOMPLETE, None, None).valid());

    let expired = subscription(status::ACTIVE, Some(past), None);
    assert!(expired.has_expired_trial() && !expired.on_trial());
}

#[laravel::test(app = common::create)]
async fn subscribed_checks_the_type_and_plans(_app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    assert!(!crenspire_billing::subscribed(&taylor, "default", &[]).await?);

    insert_subscription(&taylor, Provider::Stripe, "sub_1", |values| values).await?;

    assert!(crenspire_billing::subscribed(&taylor, "", &[]).await?);
    assert!(crenspire_billing::subscribed(&taylor, "default", &["price_monthly", "price_yearly"]).await?);
    assert!(!crenspire_billing::subscribed(&taylor, "default", &["price_pro"]).await?);
    assert!(!crenspire_billing::subscribed(&taylor, "swimming", &[]).await?);

    let abigail = user("abigail").await?;
    assert!(!crenspire_billing::subscribed(&abigail, "default", &[]).await?);
    let error = crenspire_billing::find_subscription(&abigail, "default")
        .await
        .expect_err("abigail has no subscription");
    assert_eq!(
        error.downcast_ref::<BillingError>(),
        Some(&BillingError::NoSubscription("default".into()))
    );

    Ok(())
}

#[laravel::test(app = common::create)]
async fn trials_and_grace_periods_end(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    let future = at(3 * 86_400);
    insert_subscription(&taylor, Provider::Stripe, "sub_1", |values: Values| {
        values
            .set("status", status::TRIALING)
            .set("trial_ends_at", future)
            .set("ends_at", future)
    })
    .await?;

    assert!(crenspire_billing::on_trial(&taylor, "default").await?);
    assert!(crenspire_billing::on_grace_period(&taylor, "default").await?);

    app.travel(4.days());

    assert!(!crenspire_billing::on_trial(&taylor, "default").await?);
    assert!(!crenspire_billing::subscribed(&taylor, "default", &[]).await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn the_middleware_requires_a_subscription(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;

    app.get("/dashboard").await.assert_status(401);
    app.get("/dashboard")
        .acting_as(&taylor)
        .await
        .assert_redirect_to("/pricing");
    app.get("/dashboard")
        .acting_as(&taylor)
        .header("accept", "application/json")
        .await
        .assert_status(402);

    insert_subscription(&taylor, Provider::Stripe, "sub_1", |values| values).await?;

    app.get("/dashboard").acting_as(&taylor).await.assert_ok();
    app.get("/pro").acting_as(&taylor).await.assert_status(402);

    Ok(())
}
