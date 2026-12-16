mod common;

use common::{
    RAZORPAY_KEY_ID, RAZORPAY_KEY_SECRET, insert_subscription, now, post_razorpay, razorpay_subscription, user,
};
use crenspire_billing::{
    BillingError, ChargeOptions, CheckoutOptions, PaymentSucceeded, Provider, RAZORPAY_WEBHOOK_PATH,
    SubscriptionCreated, SubscriptionUpdated, razorpay_signature, status,
};
use laravel::db::Values;
use laravel::event;
use laravel::http::Method;
use laravel::http::client;
use laravel::testing::prelude::*;

const DAY: i64 = 86_400;

/// `Authorization: Basic base64(key_id:key_secret)`, encoded by hand to need no extra crate.
fn basic_auth() -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let input = format!("{RAZORPAY_KEY_ID}:{RAZORPAY_KEY_SECRET}").into_bytes();
    let mut out = String::new();
    for chunk in input.chunks(3) {
        let b = [chunk[0], *chunk.get(1).unwrap_or(&0), *chunk.get(2).unwrap_or(&0)];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    format!("Basic {out}")
}

#[laravel::test(app = common::create_razorpay)]
async fn checkout_creates_an_incomplete_subscription(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    let events = event::fake();
    let http = client::fake()
        .with(
            "api.razorpay.com/v1/subscriptions",
            razorpay_subscription("sub_R1", "created", json!({})),
        )
        .prevent_stray_requests();

    let session = crenspire_billing::checkout(&taylor, "plan_monthly", CheckoutOptions::default()).await?;

    assert_eq!(session.id, "sub_R1");
    assert_eq!(session.url, "https://rzp.io/i/sub_R1");
    let id = taylor.id.to_string();
    let authorization = basic_auth();
    http.assert_sent(|request| {
        let body = request.data();
        *request.method() == Method::POST
            && request.has_header("authorization", &authorization)
            && body["plan_id"] == "plan_monthly"
            && body["total_count"] == 120
            && body["quantity"] == 1
            && body["notes"]["billable_id"] == id.as_str()
            && body["notes"]["subscription_type"] == "default"
    });
    app.assert_database_has(
        "billing_subscriptions",
        json!({
            "billable_id": taylor.id,
            "provider": "razorpay",
            "provider_subscription_id": "sub_R1",
            "provider_plan_id": "plan_monthly",
            "status": "incomplete",
        }),
    )
    .await;
    events.assert_dispatched_times::<SubscriptionCreated>(1);
    assert!(!crenspire_billing::subscribed(&taylor, "default", &[]).await?);

    Ok(())
}

#[laravel::test(app = common::create_razorpay)]
async fn trials_start_later(_app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    let start = now() + 7 * DAY;
    let http = client::fake()
        .with(
            "api.razorpay.com/v1/subscriptions",
            razorpay_subscription("sub_R2", "created", json!({ "start_at": start })),
        )
        .prevent_stray_requests();

    crenspire_billing::checkout(
        &taylor,
        "plan_monthly",
        CheckoutOptions {
            trial_days: 7,
            total_count: 12,
            ..CheckoutOptions::default()
        },
    )
    .await?;

    http.assert_sent(|request| request.data()["total_count"] == 12 && request.data()["start_at"].is_i64());
    let subscription = crenspire_billing::find_subscription(&taylor, "default").await?;
    assert_eq!(subscription.trial_ends_at.map(|ends| ends.as_second()), Some(start));
    assert!(subscription.on_trial());

    Ok(())
}

#[laravel::test(app = common::create_razorpay)]
async fn subscription_webhooks_sync_the_subscription(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    insert_subscription(&taylor, Provider::Razorpay, "sub_R1", |values: Values| {
        values
            .set("status", status::INCOMPLETE)
            .set("provider_plan_id", "plan_monthly")
    })
    .await?;
    let events = event::fake();
    let activated = json!({
        "entity": "event",
        "event": "subscription.activated",
        "payload": { "subscription": { "entity": razorpay_subscription("sub_R1", "active", json!({
            "customer_id": "cust_1",
            "current_end": now() + 30 * DAY,
        })) } },
    });

    post_razorpay(&app, "evt_R1", &activated).await.assert_ok();
    post_razorpay(&app, "evt_R1", &activated).await.assert_ok();

    app.assert_database_has(
        "billing_subscriptions",
        json!({ "provider_subscription_id": "sub_R1", "status": "active" }),
    )
    .await;
    app.assert_database_has(
        "billing_customers",
        json!({ "provider": "razorpay", "provider_customer_id": "cust_1", "billable_id": taylor.id }),
    )
    .await;
    events.assert_dispatched_times::<SubscriptionUpdated>(1);
    assert!(crenspire_billing::subscribed(&taylor, "default", &[]).await?);

    post_razorpay(
        &app,
        "evt_R2",
        &json!({
            "event": "subscription.charged",
            "payload": {
                "subscription": { "entity": razorpay_subscription("sub_R1", "active", json!({})) },
                "payment": { "entity": {
                    "id": "pay_1", "entity": "payment", "amount": 49900, "currency": "INR",
                    "customer_id": "cust_1", "notes": [],
                } },
            },
        }),
    )
    .await
    .assert_ok();

    let id = taylor.id.to_string();
    events.assert_dispatched_where::<PaymentSucceeded>(|event| {
        event.payment.id == "pay_1"
            && event.payment.amount == 49900
            && event.payment.currency == "inr"
            && event.payment.subscription_id.as_deref() == Some("sub_R1")
            && event.billable.as_ref().is_some_and(|billable| billable.key == id)
    });

    post_razorpay(
        &app,
        "evt_R3",
        &json!({
            "event": "subscription.halted",
            "payload": { "subscription": { "entity": razorpay_subscription("sub_R1", "halted", json!({})) } },
        }),
    )
    .await
    .assert_ok();

    app.assert_database_has(
        "billing_subscriptions",
        json!({ "provider_subscription_id": "sub_R1", "status": "unpaid" }),
    )
    .await;
    assert!(!crenspire_billing::subscribed(&taylor, "default", &[]).await?);

    Ok(())
}

#[laravel::test(app = common::create_razorpay)]
async fn webhooks_need_a_valid_signature(app: Application) {
    let body = json!({ "event": "subscription.activated", "payload": {} }).to_string();

    app.post(RAZORPAY_WEBHOOK_PATH)
        .body(body.clone())
        .await
        .assert_status(400);
    app.post(RAZORPAY_WEBHOOK_PATH)
        .header("x-razorpay-signature", razorpay_signature("wrong", body.as_bytes()))
        .body(body)
        .await
        .assert_status(400);

    app.assert_database_count("billing_webhook_events", 0).await;
}

#[laravel::test(app = common::create_razorpay)]
async fn cancel_keeps_its_end_through_later_webhooks(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    insert_subscription(&taylor, Provider::Razorpay, "sub_R1", |values: Values| {
        values.set("provider_plan_id", "plan_monthly")
    })
    .await?;
    let current_end = now() + 20 * DAY;
    let ended = now();
    let http = client::fake()
        .with(
            "api.razorpay.com/v1/subscriptions/sub_R1/cancel",
            move |request: &client::Request| {
                if request.data()["cancel_at_cycle_end"] == 0 {
                    razorpay_subscription("sub_R1", "cancelled", json!({ "ended_at": ended }))
                } else {
                    razorpay_subscription("sub_R1", "active", json!({ "current_end": current_end }))
                }
            },
        )
        .prevent_stray_requests();

    let subscription = crenspire_billing::cancel(&taylor, "default").await?;
    assert_eq!(subscription.ends_at.map(|ends| ends.as_second()), Some(current_end));
    assert!(subscription.on_grace_period());
    http.assert_sent(|request| request.data()["cancel_at_cycle_end"] == 1);

    // Razorpay's entity doesn't show the scheduled cancellation, so a later webhook keeps it.
    post_razorpay(
        &app,
        "evt_R9",
        &json!({
            "event": "subscription.charged",
            "payload": { "subscription": { "entity": razorpay_subscription("sub_R1", "active", json!({})) } },
        }),
    )
    .await
    .assert_ok();
    assert!(crenspire_billing::on_grace_period(&taylor, "default").await?);

    let error = crenspire_billing::resume(&taylor, "default")
        .await
        .expect_err("unsupported");
    assert!(matches!(
        error.downcast_ref::<BillingError>(),
        Some(BillingError::Unsupported { .. })
    ));

    let subscription = crenspire_billing::cancel_now(&taylor, "default").await?;
    assert_eq!(subscription.status, status::CANCELED);
    assert!(!subscription.valid());

    Ok(())
}

#[laravel::test(app = common::create_razorpay)]
async fn there_is_no_portal_or_swap(_app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    insert_subscription(&taylor, Provider::Razorpay, "sub_R1", |values| values).await?;
    let http = client::fake().prevent_stray_requests();

    let error = crenspire_billing::portal_url(&taylor, None)
        .await
        .expect_err("unsupported");
    assert!(matches!(
        error.downcast_ref::<BillingError>(),
        Some(BillingError::Unsupported { .. })
    ));
    let error = crenspire_billing::swap(&taylor, "default", "plan_yearly", true)
        .await
        .expect_err("unsupported");
    assert!(matches!(
        error.downcast_ref::<BillingError>(),
        Some(BillingError::Unsupported { .. })
    ));
    http.assert_nothing_sent();

    Ok(())
}

#[laravel::test(app = common::create_razorpay)]
async fn charge_creates_a_payment_link(app: Application) -> laravel::Result<()> {
    let taylor = user("taylor").await?;
    let events = event::fake();
    let http = client::fake()
        .with(
            "api.razorpay.com/v1/payment_links",
            json!({ "id": "plink_1", "short_url": "https://rzp.io/i/plink1" }),
        )
        .prevent_stray_requests();

    let session = crenspire_billing::charge(
        &taylor,
        ChargeOptions {
            amount: 49900,
            description: "Panel design review".into(),
            success_url: Some("https://example.com/thanks".into()),
            ..ChargeOptions::default()
        },
    )
    .await?;

    assert_eq!(session.url, "https://rzp.io/i/plink1");
    http.assert_sent(|request| {
        let body = request.data();
        body["amount"] == 49900
            && body["currency"] == "INR"
            && body["callback_url"] == "https://example.com/thanks"
            && body["customer"]["email"] == "taylor@example.com"
    });

    post_razorpay(
        &app,
        "evt_P1",
        &json!({
            "event": "payment_link.paid",
            "payload": {
                "payment_link": { "entity": {
                    "id": "plink_1", "amount_paid": 49900, "currency": "INR",
                    "notes": { "billable_type": "user", "billable_id": taylor.id.to_string() },
                } },
                "payment": { "entity": { "id": "pay_9", "amount": 49900, "currency": "INR", "notes": [] } },
            },
        }),
    )
    .await
    .assert_ok();

    let id = taylor.id.to_string();
    events.assert_dispatched_where::<PaymentSucceeded>(|event| {
        event.payment.id == "pay_9" && event.billable.as_ref().is_some_and(|billable| billable.key == id)
    });

    Ok(())
}
