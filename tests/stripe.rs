mod common;

use common::{STRIPE_SECRET, insert_customer, insert_subscription, now, post_stripe, stripe_subscription, user};
use crenspire_billing::{
    BillingError, ChargeOptions, CheckoutOptions, CustomerOptions, PaymentFailed, PaymentSucceeded, Provider,
    STRIPE_WEBHOOK_PATH, SubscriptionCancelled, SubscriptionCreated, WebhookHandled, status, stripe_signature,
};
use laravel::event;
use laravel::http::Method;
use laravel::http::client;
use laravel::testing::prelude::*;

const DAY: i64 = 86_400;

#[laravel::test(app = common::create)]
async fn checkout_creates_the_customer_and_a_session(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    let http = client::fake()
        .with(
            "api.stripe.com/v1/customers",
            json!({ "id": "cus_123", "object": "customer" }),
        )
        .with(
            "api.stripe.com/v1/checkout/sessions",
            json!({ "id": "cs_test_1", "url": "https://checkout.stripe.com/c/pay/cs_test_1" }),
        )
        .prevent_stray_requests();

    let session = crenspire_billing::checkout(
        &taylor,
        "price_monthly",
        CheckoutOptions {
            trial_days: 14,
            success_url: Some("https://example.com/done".into()),
            cancel_url: Some("https://example.com/pricing".into()),
            ..CheckoutOptions::default()
        },
    )
    .await?;

    assert_eq!(session.id, "cs_test_1");
    assert_eq!(session.url, "https://checkout.stripe.com/c/pay/cs_test_1");
    let id = taylor.id.to_string();
    http.assert_sent(|request| {
        let data = request.data();
        *request.method() == Method::POST
            && request.url() == "https://api.stripe.com/v1/customers"
            && request.has_header("authorization", &format!("Bearer {STRIPE_SECRET}"))
            && data["email"] == "taylor@example.com"
            && data["metadata[billable_type]"] == "user"
            && data["metadata[billable_id]"] == id.as_str()
    });
    http.assert_sent(|request| {
        let data = request.data();
        request.url() == "https://api.stripe.com/v1/checkout/sessions"
            && data["mode"] == "subscription"
            && data["customer"] == "cus_123"
            && data["line_items[0][price]"] == "price_monthly"
            && data["subscription_data[trial_period_days]"] == "14"
            && data["subscription_data[metadata][billable_id]"] == id.as_str()
            && data["subscription_data[metadata][subscription_type]"] == "default"
    });
    app.assert_database_has(
        "billing_customers",
        json!({ "billable_type": "user", "billable_id": taylor.id, "provider": "stripe", "provider_customer_id": "cus_123" }),
    )
    .await;

    // A second checkout reuses the customer.
    crenspire_billing::checkout(&taylor, "price_monthly", CheckoutOptions::default()).await?;
    http.assert_sent_count(3);
    app.assert_database_count("billing_customers", 1).await;

    Ok(())
}

#[laravel::test(app = common::create)]
async fn stripe_errors_become_provider_errors(_app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    let _http = client::fake().with(
        "api.stripe.com/*",
        client::response().status(400).json(json!({
            "error": { "type": "invalid_request_error", "code": "resource_missing", "message": "No such price" }
        })),
    );

    let error = crenspire_billing::checkout(&taylor, "price_nope", CheckoutOptions::default())
        .await
        .expect_err("the checkout should fail");

    match error.downcast_ref::<BillingError>() {
        Some(BillingError::Provider { status, message, .. }) => {
            assert_eq!(*status, 400);
            assert_eq!(message, "No such price");
        }
        other => panic!("expected a provider error, got {other:?}"),
    }

    Ok(())
}

fn without_secret() -> Application {
    common::configure().with_env("STRIPE_SECRET", "").create()
}

#[laravel::test(app = without_secret)]
async fn a_missing_secret_is_reported_when_used(_app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    let http = client::fake();

    let error = crenspire_billing::create_customer(&taylor, CustomerOptions::default())
        .await
        .expect_err("creating the customer should fail");

    assert!(matches!(
        error.downcast_ref::<BillingError>(),
        Some(BillingError::NotConfigured {
            setting: "STRIPE_SECRET",
            ..
        })
    ));
    http.assert_nothing_sent();

    Ok(())
}

#[laravel::test(app = common::create)]
async fn subscription_webhooks_sync_the_subscription(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    let events = event::fake();
    let period_end = now() + 30 * DAY;
    let created = json!({
        "id": "evt_1",
        "type": "customer.subscription.created",
        "data": { "object": stripe_subscription("sub_1", "active", "price_monthly", period_end, json!({
            "metadata": { "billable_type": "user", "billable_id": taylor.id.to_string(), "subscription_type": "default" },
        })) },
    });

    post_stripe(&app, &created).await.assert_ok();
    // Stripe retries; the second delivery changes nothing.
    post_stripe(&app, &created).await.assert_ok();

    app.assert_database_has(
        "billing_subscriptions",
        json!({
            "billable_type": "user",
            "billable_id": taylor.id,
            "provider": "stripe",
            "type": "default",
            "provider_subscription_id": "sub_1",
            "provider_plan_id": "price_monthly",
            "status": "active",
        }),
    )
    .await;
    app.assert_database_has(
        "billing_customers",
        json!({ "provider_customer_id": "cus_123", "billable_id": taylor.id }),
    )
    .await;
    app.assert_database_count("billing_webhook_events", 1).await;
    events.assert_dispatched_times::<SubscriptionCreated>(1);
    events.assert_dispatched_times::<WebhookHandled>(1);
    assert!(crenspire_billing::subscribed(&taylor, "default", &[]).await?);

    post_stripe(
        &app,
        &json!({
            "id": "evt_2",
            "type": "customer.subscription.updated",
            "data": { "object": stripe_subscription("sub_1", "active", "price_monthly", period_end, json!({
                "cancel_at_period_end": true,
            })) },
        }),
    )
    .await
    .assert_ok();

    events.assert_dispatched_where::<SubscriptionCancelled>(|event| {
        event.subscription.ends_at.map(|ends| ends.as_second()) == Some(period_end)
    });
    assert!(crenspire_billing::on_grace_period(&taylor, "default").await?);

    post_stripe(
        &app,
        &json!({
            "id": "evt_3",
            "type": "customer.subscription.deleted",
            "data": { "object": stripe_subscription("sub_1", "canceled", "price_monthly", period_end, json!({
                "ended_at": now(),
            })) },
        }),
    )
    .await
    .assert_ok();

    app.assert_database_has(
        "billing_subscriptions",
        json!({ "provider_subscription_id": "sub_1", "status": "canceled" }),
    )
    .await;
    assert!(!crenspire_billing::subscribed(&taylor, "default", &[]).await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn a_completed_checkout_fetches_its_subscription(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    insert_customer(&taylor, Provider::Stripe, "cus_123").await?;
    let period_end = now() + 30 * DAY;
    let http = client::fake()
        .with(
            "api.stripe.com/v1/subscriptions/sub_9",
            stripe_subscription(
                "sub_9",
                "trialing",
                "price_monthly",
                period_end,
                json!({ "trial_end": period_end }),
            ),
        )
        .prevent_stray_requests();

    post_stripe(
        &app,
        &json!({
            "id": "evt_10",
            "type": "checkout.session.completed",
            "data": { "object": {
                "id": "cs_1", "mode": "subscription", "customer": "cus_123", "subscription": "sub_9",
                "payment_status": "paid", "metadata": {},
            } },
        }),
    )
    .await
    .assert_ok();

    http.assert_sent(|request| {
        *request.method() == Method::GET && request.url() == "https://api.stripe.com/v1/subscriptions/sub_9"
    });
    // The subscription had no metadata, so its customer tied it to the user.
    app.assert_database_has(
        "billing_subscriptions",
        json!({ "billable_id": taylor.id, "provider_subscription_id": "sub_9", "status": "trialing" }),
    )
    .await;
    assert!(crenspire_billing::on_trial(&taylor, "default").await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn payment_webhooks_dispatch_payment_events(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    insert_customer(&taylor, Provider::Stripe, "cus_123").await?;
    let events = event::fake();

    post_stripe(
        &app,
        &json!({
            "id": "evt_20",
            "type": "checkout.session.completed",
            "data": { "object": {
                "id": "cs_2", "mode": "payment", "customer": "cus_123", "payment_intent": "pi_1",
                "payment_status": "paid", "amount_total": 4999, "currency": "usd", "metadata": { "order": "42" },
            } },
        }),
    )
    .await
    .assert_ok();
    post_stripe(
        &app,
        &json!({
            "id": "evt_21",
            "type": "invoice.payment_failed",
            "data": { "object": {
                "id": "in_1", "customer": "cus_123", "subscription": "sub_1",
                "amount_paid": 0, "amount_due": 1500, "currency": "usd",
            } },
        }),
    )
    .await
    .assert_ok();

    let id = taylor.id.to_string();
    events.assert_dispatched_where::<PaymentSucceeded>(|event| {
        event.payment.id == "pi_1"
            && event.payment.amount == 4999
            && event.payment.metadata.get("order").map(String::as_str) == Some("42")
            && event.billable.as_ref().is_some_and(|billable| billable.key == id)
    });
    events.assert_dispatched_where::<PaymentFailed>(|event| {
        event.payment.id == "in_1"
            && event.payment.amount == 1500
            && event.payment.subscription_id.as_deref() == Some("sub_1")
    });

    Ok(())
}

#[laravel::test(app = common::create)]
async fn webhooks_need_a_valid_signature(app: Application) {
    let body = json!({ "id": "evt_1", "type": "customer.subscription.created", "data": { "object": {} } }).to_string();
    let timestamp = now();

    app.post(STRIPE_WEBHOOK_PATH)
        .body(body.clone())
        .await
        .assert_status(400);
    app.post(STRIPE_WEBHOOK_PATH)
        .header(
            "stripe-signature",
            format!(
                "t={timestamp},v1={}",
                stripe_signature("whsec_wrong", timestamp, body.as_bytes())
            ),
        )
        .body(body.clone())
        .await
        .assert_status(400);
    let old = timestamp - 3600;
    app.post(STRIPE_WEBHOOK_PATH)
        .header(
            "stripe-signature",
            format!(
                "t={old},v1={}",
                stripe_signature(common::STRIPE_WEBHOOK_SECRET, old, body.as_bytes())
            ),
        )
        .body(body)
        .await
        .assert_status(400);

    app.assert_database_count("billing_webhook_events", 0).await;
}

#[laravel::test(app = common::create)]
async fn cancel_resume_and_cancel_now(_app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    insert_subscription(&taylor, Provider::Stripe, "sub_1", |values| values).await?;
    let period_end = now() + 10 * DAY;
    let ended = now();
    let events = event::fake();
    let http = client::fake()
        .with(
            "api.stripe.com/v1/subscriptions/sub_1",
            move |request: &client::Request| {
                if *request.method() == Method::DELETE {
                    stripe_subscription(
                        "sub_1",
                        "canceled",
                        "price_monthly",
                        period_end,
                        json!({ "ended_at": ended }),
                    )
                } else if request.data()["cancel_at_period_end"] == "true" {
                    stripe_subscription(
                        "sub_1",
                        "active",
                        "price_monthly",
                        period_end,
                        json!({ "cancel_at_period_end": true }),
                    )
                } else {
                    stripe_subscription("sub_1", "active", "price_monthly", period_end, json!({}))
                }
            },
        )
        .prevent_stray_requests();

    let subscription = crenspire_billing::cancel(&taylor, "default").await?;
    assert!(subscription.on_grace_period() && subscription.valid());
    assert_eq!(subscription.ends_at.map(|ends| ends.as_second()), Some(period_end));
    events.assert_dispatched_times::<SubscriptionCancelled>(1);

    let subscription = crenspire_billing::resume(&taylor, "default").await?;
    assert!(subscription.ends_at.is_none() && !subscription.canceled());
    http.assert_sent(|request| request.data()["cancel_at_period_end"] == "false");

    let error = crenspire_billing::resume(&taylor, "default")
        .await
        .expect_err("not on grace period");
    assert_eq!(
        error.downcast_ref::<BillingError>(),
        Some(&BillingError::NotOnGracePeriod)
    );

    let subscription = crenspire_billing::cancel_now(&taylor, "default").await?;
    assert_eq!(subscription.status, status::CANCELED);
    assert!(!subscription.valid());
    assert!(!crenspire_billing::subscribed(&taylor, "default", &[]).await?);

    Ok(())
}

#[laravel::test(app = common::create)]
async fn swap_replaces_the_items_price(_app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    insert_subscription(&taylor, Provider::Stripe, "sub_1", |values| values).await?;
    let period_end = now() + 10 * DAY;
    let http = client::fake()
        .with(
            "api.stripe.com/v1/subscriptions/sub_1",
            move |request: &client::Request| {
                let price = if *request.method() == Method::GET {
                    "price_monthly"
                } else {
                    "price_yearly"
                };
                stripe_subscription("sub_1", "active", price, period_end, json!({}))
            },
        )
        .prevent_stray_requests();

    let subscription = crenspire_billing::swap(&taylor, "default", "price_yearly", false).await?;

    assert_eq!(subscription.provider_plan_id, "price_yearly");
    http.assert_sent(|request| {
        let data = request.data();
        *request.method() == Method::POST
            && data["items[0][id]"] == "si_123"
            && data["items[0][price]"] == "price_yearly"
            && data["proration_behavior"] == "none"
    });

    Ok(())
}

#[laravel::test(app = common::create)]
async fn portal_and_charge(_app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;

    let error = crenspire_billing::portal_url(&taylor, None)
        .await
        .expect_err("no customer yet");
    assert_eq!(
        error.downcast_ref::<BillingError>(),
        Some(&BillingError::NoCustomer(Provider::Stripe))
    );

    insert_customer(&taylor, Provider::Stripe, "cus_123").await?;
    let http = client::fake()
        .with(
            "api.stripe.com/v1/billing_portal/sessions",
            json!({ "url": "https://billing.stripe.com/p/session/1" }),
        )
        .with(
            "api.stripe.com/v1/checkout/sessions",
            json!({ "id": "cs_9", "url": "https://checkout.stripe.com/c/pay/cs_9" }),
        )
        .prevent_stray_requests();

    let portal = crenspire_billing::portal_url(&taylor, Some("https://example.com/account")).await?;
    assert_eq!(portal, "https://billing.stripe.com/p/session/1");

    let session = crenspire_billing::charge(
        &taylor,
        ChargeOptions {
            amount: 4999,
            description: "Design review".into(),
            success_url: Some("https://example.com/thanks".into()),
            ..ChargeOptions::default()
        },
    )
    .await?;
    assert_eq!(session.url, "https://checkout.stripe.com/c/pay/cs_9");
    http.assert_sent(|request| {
        let data = request.data();
        request.url() == "https://api.stripe.com/v1/billing_portal/sessions"
            && data["customer"] == "cus_123"
            && data["return_url"] == "https://example.com/account"
    });
    http.assert_sent(|request| {
        let data = request.data();
        request.url() == "https://api.stripe.com/v1/checkout/sessions"
            && data["mode"] == "payment"
            && data["customer"] == "cus_123"
            && data["line_items[0][price_data][currency]"] == "usd"
            && data["line_items[0][price_data][unit_amount]"] == "4999"
            && data["line_items[0][price_data][product_data][name]"] == "Design review"
    });

    Ok(())
}
