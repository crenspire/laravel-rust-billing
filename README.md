# Billing

<!-- crenspire:header -->
![Laravel Rust 0.4](https://img.shields.io/badge/Laravel%20Rust-0.4-ff2d20) ![Rust 1.99+](https://img.shields.io/badge/rust-1.99%2B-dea584) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Also available for Laravel Go: [crenspire/laravel-go-billing](https://github.com/crenspire/laravel-go-billing).

<!-- crenspire:docs -->
**Documentation:** [crenspire.github.io/laravel-rust-billing](https://crenspire.github.io/laravel-rust-billing/)

Subscriptions and one-off payments for [Laravel Rust](https://github.com/laravel/rust-framework), in the spirit of Laravel Cashier, with **Stripe** and **Razorpay** behind one provider-neutral API. It is the Rust counterpart of the Go package `github.com/crenspire/laravel-go-billing`: same tables, columns, and environment variables, so both stacks can share a database.

> [!NOTE]
> The crate targets Laravel Rust 0.4, which is in beta, and may need changes when the framework releases breaking changes.

> [!WARNING]
> The crate calls Stripe's and Razorpay's REST APIs directly through the framework's HTTP client, without their SDKs, and several fields were written from memory. **Check every field in [Provider fields to verify](#provider-fields-to-verify) against the providers' API references, in test mode, before you take real payments.**

## Installation

```shell
cargo add crenspire-billing
```

Until the crate is published on crates.io, add it from GitHub instead:

```shell
cargo add crenspire-billing --git https://github.com/crenspire/laravel-rust-billing
```

Register the provider in `src/app.rs` and run your migrations (`billing_customers`, `billing_subscriptions`, `billing_webhook_events`):

```rust
use crenspire_billing::BillingServiceProvider;

Application::configure().with_providers(|providers| {
    providers.add(BillingServiceProvider);
});
```

## Configuration

| Variable | Default | Meaning |
| --- | --- | --- |
| `BILLING_PROVIDER` | `stripe` | `stripe` or `razorpay`. |
| `BILLING_CURRENCY` | `usd` (Stripe), `inr` (Razorpay) | Currency of one-off charges. |
| `BILLING_KEY_TYPE` | `int` | Type of `billable_id`: `int`, `uuid`, or `string`. Set it before the first migration. |
| `BILLING_WEBHOOKS` | `true` | Register the webhook routes. |
| `STRIPE_KEY` / `STRIPE_SECRET` / `STRIPE_WEBHOOK_SECRET` | none | Stripe's publishable key, secret key, and endpoint signing secret. |
| `STRIPE_WEBHOOK_TOLERANCE` | `300` | Seconds a webhook's signed timestamp may be off. |
| `STRIPE_API_VERSION` | account default | Pins `Stripe-Version` (recommended). |
| `RAZORPAY_KEY_ID` / `RAZORPAY_KEY_SECRET` / `RAZORPAY_WEBHOOK_SECRET` | none | Razorpay's keys and webhook secret. |
| `RAZORPAY_TOTAL_COUNT` | `120` | Billing cycles of a new Razorpay subscription. |

An unknown provider or key type stops the application from starting; a bad currency, a publishable key in `STRIPE_SECRET`, or a zero tolerance or count stops it from booting. Missing keys don't: a call that needs one fails with `BillingError::NotConfigured`. Change settings in code with `config.section_mut::<BillingConfig>()`.

## Billable models

Implement `Billable` on any model (both methods are optional):

```rust
impl crenspire_billing::Billable for User {
    fn billing_email(&self) -> Option<String> { Some(self.email.clone()) }
    fn billing_name(&self) -> Option<String> { Some(self.name.clone()) }
}
```

## Usage

```rust
use crenspire_billing::{ChargeOptions, CheckoutOptions};

// Subscribe: a Stripe price ID or a Razorpay plan ID.
let checkout = crenspire_billing::checkout(&user, "price_monthly", CheckoutOptions {
    trial_days: 14,
    success_url: Some("https://example.com/billing/done".into()),
    cancel_url: Some("https://example.com/pricing".into()),
    ..CheckoutOptions::default()
}).await?;
// Redirect::to(checkout.url)

crenspire_billing::subscribed(&user, "default", &[]).await?;
crenspire_billing::subscribed(&user, "default", &["price_pro"]).await?;
crenspire_billing::on_trial(&user, "default").await?;
crenspire_billing::on_grace_period(&user, "default").await?;
let sub = crenspire_billing::find_subscription(&user, "default").await?; // sub.valid(), sub.active(), sub.ended(), ...

crenspire_billing::cancel(&user, "default").await?;      // at period end
crenspire_billing::resume(&user, "default").await?;      // Stripe only
crenspire_billing::cancel_now(&user, "default").await?;
crenspire_billing::swap(&user, "default", "price_yearly", true).await?; // Stripe only

let portal = crenspire_billing::portal_url(&user, Some("https://example.com/account")).await?; // Stripe only

let payment = crenspire_billing::charge(&user, ChargeOptions {
    amount: 49900,
    description: "Panel design review".into(),
    success_url: Some("https://example.com/thanks".into()),
    ..ChargeOptions::default()
}).await?;
```

Customers: `create_customer(&user, CustomerOptions::default())` and `customer_of(&user)`. With Stripe the subscription is stored when its webhook arrives (or call `sync_subscription(Provider::Stripe, "sub_...")`); Razorpay's checkout creates the subscription at once, stored as `incomplete` until the customer authorizes it.

## Webhooks and events

`POST /billing/stripe/webhook` and `POST /billing/razorpay/webhook` are registered without a session or CSRF check. They verify the signature against the raw body, record the event ID in `billing_webhook_events` (so retries are handled once), sync the subscription, and dispatch `SubscriptionCreated`, `SubscriptionUpdated`, `SubscriptionCancelled`, `PaymentSucceeded`, `PaymentFailed`, and `WebhookHandled` (every verified webhook, with its payload). Everything runs in one transaction, so events reach listeners after it commits, and a failure makes the provider retry.

Enable on Stripe: `customer.subscription.created|updated|deleted`, `checkout.session.completed`, `checkout.session.async_payment_succeeded|failed`, `invoice.payment_succeeded|failed`. On Razorpay: `subscription.*`, `payment_link.paid`, `payment.failed`.

## Middleware

```rust
route.middleware(RequireSubscription::<User>::new().redirect_to("/pricing")).group(|route| {
    route.get("/dashboard", dashboard);
});
route.get("/reports", reports).middleware(RequireSubscription::<User>::new().plans(["price_pro"]));
```

Guests get `401`; users without a valid subscription are redirected, or get `402` (`BillingError::SubscriptionRequired`) when no redirect is set or the request expects JSON.

## Provider differences

| | Stripe | Razorpay |
| --- | --- | --- |
| Checkout | Checkout Session; subscription stored by webhook | Subscription created at once; `short_url` page; stored as `incomplete` |
| Trials | `trial_period_days` | `start_at` in the future |
| Cancel at period end | `cancel_at_period_end=true` | `cancel_at_cycle_end=1` |
| Resume | yes | no (`BillingError::Unsupported`) |
| Swap | yes (item price swap) | no (`BillingError::Unsupported`) |
| Customer portal | yes | no (`BillingError::Unsupported`) |
| One-off charge | Checkout Session, `mode=payment` | Payment link |

## Provider fields to verify

These were written from memory, not from the providers' current references. Verify each before production.

**Stripe** (form-encoded, `Authorization: Bearer <secret>`, base `https://api.stripe.com/v1`):

- `POST /customers`: `email`, `name`, `metadata[...]`.
- `POST /checkout/sessions`: `mode`, `customer`, `customer_email`, `line_items[0][price]`, `line_items[0][quantity]`, `line_items[0][price_data][currency|unit_amount|product_data][name]]`, `success_url`, `cancel_url`, `subscription_data[trial_period_days]`, `subscription_data[metadata][...]`, `payment_intent_data[metadata][...]`. Response `id`, `url`.
- `POST /billing_portal/sessions`: `customer`, `return_url`; response `url`. The portal must be configured in the dashboard.
- Subscription object: `status`, `customer`, `cancel_at_period_end`, `cancel_at`, `canceled_at`, `ended_at`, `trial_end`, `metadata`, `items.data[].id|quantity|price.id`, and **`current_period_end`, which newer API versions (2025-03-31.basil and later) moved from the subscription to `items.data[]`**; the package reads both. Pin `STRIPE_API_VERSION`.
- `POST /subscriptions/{id}` with `cancel_at_period_end`, and with `items[0][id]`, `items[0][price]`, `items[0][quantity]`, `proration_behavior` (`create_prorations`/`none`); `DELETE /subscriptions/{id}`.
- Webhooks: `Stripe-Signature: t=...,v1=...`, HMAC-SHA256 of `"{t}.{body}"` with the whole `whsec_...` string as the key. Checkout Session fields `mode`, `subscription`, `payment_intent`, `payment_status`, `amount_total`, `currency`, `metadata`. Invoice fields `customer`, `amount_paid`, `amount_due`, `currency`, and `subscription`, **which newer API versions moved to `parent.subscription_details.subscription`**; the package reads both.

**Razorpay** (JSON, HTTP basic auth `key_id:key_secret`, base `https://api.razorpay.com/v1`):

- `POST /customers`: `name`, `email`, `fail_existing: "0"`, `notes`. Check whether `name` or `contact` is required.
- `POST /subscriptions`: `plan_id`, `total_count` (required), `quantity`, `customer_notify`, `start_at`, `notes`. Response `id`, `status`, `short_url`. The package doesn't send `customer_id` (unsure it's accepted); the customer is learned from webhooks.
- Subscription entity: `status` values, `customer_id`, `current_end`, `start_at`, `ended_at`, `end_at`, `quantity`, `notes` (**sent as `[]` when empty**; the package accepts both).
- `POST /subscriptions/{id}/cancel` with `cancel_at_cycle_end` as `1`/`0` (check whether a boolean is expected), and **whether the entity shows a scheduled cancellation**: the package assumes it doesn't and keeps its stored `ends_at`.
- `POST /payment_links`: `amount` (paise), `currency` (uppercase), `description`, `customer{name,email}`, `callback_url`, `callback_method: "get"`, `notes`. Response `id`, `short_url`.
- Webhooks: `X-Razorpay-Signature` (hex HMAC-SHA256 of the raw body), **`X-Razorpay-Event-Id` header** for idempotency (the package falls back to a hash of the body), payload shape `{"event", "payload": {"subscription": {"entity"}, "payment": {"entity"}, "payment_link": {"entity"}}}`, and payment fields `id`, `amount`, `currency`, `customer_id`, `notes`.
- Error body `{"error": {"code", "description"}}`.

## Testing

Fake the providers with `client::fake()` and sign webhooks with `stripe_signature(secret, timestamp, body)` or `razorpay_signature(secret, body)`; see `tests/`. Run `cargo test`.

## Roadmap

- Razorpay plan swaps and pause/resume, once verified.
- Stripe quantities, coupons, and invoices.
- Queued webhook processing and a `billing:sync` command.

## More packages

This package is one of crenspire's community packages for Laravel Rust. See them all at [github.com/crenspire](https://github.com/crenspire).

## License

MIT. See [LICENSE](LICENSE).
