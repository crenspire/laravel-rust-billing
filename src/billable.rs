//! The API on billable models: customers, checkouts, checks, and changes.

use std::collections::BTreeMap;

use laravel::db::{self, Values, col};
use laravel::model::Model;

use crate::config::{BillingConfig, Provider};
use crate::error::BillingError;
use crate::models::{BillableRef, CUSTOMERS, Customer, DEFAULT_TYPE, SUBSCRIPTIONS, Subscription, status};
use crate::provider::{self, CheckoutSession, CustomerParams, PaymentParams, RemoteSubscription, SubscriptionParams};
use crate::sync::{self, metadata_for};

/// A model that can be billed, usually your `User`. Both methods are optional: they fill in a new
/// customer's details when the options don't.
///
/// ```no_run
/// # use laravel::model::model;
/// # #[model] pub struct User { pub id: i64, pub name: String, pub email: String }
/// impl crenspire_billing::Billable for User {
///     fn billing_email(&self) -> Option<String> {
///         Some(self.email.clone())
///     }
///
///     fn billing_name(&self) -> Option<String> {
///         Some(self.name.clone())
///     }
/// }
/// ```
pub trait Billable: Model {
    /// The email address of a new customer.
    fn billing_email(&self) -> Option<String> {
        None
    }

    /// The name of a new customer.
    fn billing_name(&self) -> Option<String> {
        None
    }
}

/// Options of [`create_customer`].
#[derive(Debug, Clone, Default)]
pub struct CustomerOptions {
    /// The provider to create the customer at, `BILLING_PROVIDER` unless set.
    pub provider: Option<Provider>,
    /// Overrides [`Billable::billing_email`].
    pub email: Option<String>,
    /// Overrides [`Billable::billing_name`].
    pub name: Option<String>,
    /// Stored with the customer, beside the package's own `billable_type` and `billable_id`.
    pub metadata: BTreeMap<String, String>,
}

/// Options of a subscription [`checkout`].
#[derive(Debug, Clone, Default)]
pub struct CheckoutOptions {
    /// The subscription's type, [`DEFAULT_TYPE`] unless set.
    pub r#type: Option<String>,
    /// The number of seats, 1 unless set.
    pub quantity: Option<i64>,
    /// Starts the subscription with a trial: Stripe's `trial_period_days`, Razorpay's `start_at`.
    pub trial_days: u32,
    /// How many cycles a Razorpay subscription runs for, `RAZORPAY_TOTAL_COUNT` unless set.
    pub total_count: u32,
    /// Where Stripe sends the customer after paying. Razorpay's page doesn't redirect.
    pub success_url: Option<String>,
    /// Where Stripe sends a customer who goes back.
    pub cancel_url: Option<String>,
    /// Overrides [`Billable::billing_email`] for a new Stripe customer.
    pub email: Option<String>,
    /// Overrides [`Billable::billing_name`] for a new Stripe customer.
    pub name: Option<String>,
    /// Stored with the subscription, beside the package's own.
    pub metadata: BTreeMap<String, String>,
    /// Overrides `BILLING_PROVIDER`.
    pub provider: Option<Provider>,
}

/// Options of a one-off [`charge`].
#[derive(Debug, Clone, Default)]
pub struct ChargeOptions {
    /// The amount in the currency's smallest unit (cents, paise).
    pub amount: i64,
    /// The lowercase ISO currency, `BILLING_CURRENCY` unless set.
    pub currency: Option<String>,
    /// What is bought; Stripe shows it as the product's name.
    pub description: String,
    /// Charges a Stripe price ID instead of the amount.
    pub price: Option<String>,
    /// Multiplies the amount or price, 1 unless set.
    pub quantity: Option<i64>,
    /// Where the customer goes after paying (Razorpay's `callback_url`).
    pub success_url: Option<String>,
    /// Where Stripe sends a customer who goes back.
    pub cancel_url: Option<String>,
    /// Overrides [`Billable::billing_email`].
    pub email: Option<String>,
    /// Overrides [`Billable::billing_name`].
    pub name: Option<String>,
    /// Stored with the payment; put your order's ID here to find it in [`PaymentSucceeded`].
    ///
    /// [`PaymentSucceeded`]: crate::PaymentSucceeded
    pub metadata: BTreeMap<String, String>,
    /// Overrides `BILLING_PROVIDER`.
    pub provider: Option<Provider>,
}

pub(crate) fn config() -> BillingConfig {
    laravel::config().section::<BillingConfig>().clone()
}

fn kind_or_default(kind: &str) -> &str {
    if kind.is_empty() { DEFAULT_TYPE } else { kind }
}

async fn stored_customer(
    config: &BillingConfig,
    owner: &BillableRef,
    provider: Provider,
) -> laravel::Result<Option<Customer>> {
    db::table(CUSTOMERS)
        .filter(col("billable_type").eq(owner.morph.clone()))
        .filter(col("billable_id").eq(owner.bind(config.key_type)?))
        .filter(col("provider").eq(provider.as_str()))
        .first::<Customer>()
        .await
}

/// `model`'s customer at `BILLING_PROVIDER`.
///
/// # Errors
///
/// Fails with [`BillingError::NoCustomer`] when `model` isn't a customer yet, or when the query
/// fails.
pub async fn customer_of<M: Billable>(model: &M) -> laravel::Result<Customer> {
    let config = config();
    stored_customer(&config, &BillableRef::of(model), config.provider)
        .await?
        .ok_or_else(|| BillingError::NoCustomer(config.provider).into())
}

/// `model`'s customer at the provider, created there first if `model` has none.
///
/// # Errors
///
/// Fails when the provider isn't configured or refuses, or when a query fails.
pub async fn create_customer<M: Billable>(model: &M, options: CustomerOptions) -> laravel::Result<Customer> {
    let config = config();
    ensure_customer(&config, model, options).await
}

async fn ensure_customer<M: Billable>(
    config: &BillingConfig,
    model: &M,
    options: CustomerOptions,
) -> laravel::Result<Customer> {
    let provider = options.provider.unwrap_or(config.provider);
    let owner = BillableRef::of(model);
    if let Some(customer) = stored_customer(config, &owner, provider).await? {
        return Ok(customer);
    }

    let email = options.email.or_else(|| model.billing_email());
    let name = options.name.or_else(|| model.billing_name());
    let id = provider::create_customer(
        config,
        provider,
        CustomerParams {
            email: email.clone(),
            name,
            metadata: metadata_for(&owner, &options.metadata, None),
        },
    )
    .await?;

    let now = laravel::now().timestamp();
    // Another request may have created one at the same time; the first stored wins.
    db::table(CUSTOMERS)
        .insert_or_ignore(
            Values::new()
                .set("billable_type", owner.morph.clone())
                .set("billable_id", owner.bind(config.key_type)?)
                .set("provider", provider.as_str())
                .set("provider_customer_id", id)
                .set("email", email)
                .set("created_at", now)
                .set("updated_at", now),
        )
        .await?;

    stored_customer(config, &owner, provider)
        .await?
        .ok_or_else(|| BillingError::NoCustomer(provider).into())
}

/// Starts a hosted checkout that subscribes `model` to `plan`, a Stripe price ID or a Razorpay
/// plan ID. Redirect the customer to the session's URL:
///
/// ```no_run
/// use crenspire_billing::CheckoutOptions;
/// # use laravel::model::model;
/// # #[model] pub struct User { pub id: i64 }
/// # impl crenspire_billing::Billable for User {}
///
/// # async fn example(user: User) -> laravel::Result<laravel::http::Redirect> {
/// let checkout = crenspire_billing::checkout(&user, "price_monthly", CheckoutOptions {
///     trial_days: 14,
///     success_url: Some("https://example.com/billing/done".into()),
///     cancel_url: Some("https://example.com/pricing".into()),
///     ..CheckoutOptions::default()
/// })
/// .await?;
///
/// Ok(laravel::http::Redirect::to(checkout.url))
/// # }
/// ```
///
/// With Stripe, the subscription is stored when its webhook arrives. Razorpay creates the
/// subscription at once, so it is stored now, as `incomplete` until the customer authorizes it.
///
/// # Errors
///
/// Fails when the provider isn't configured or refuses, or when a query fails.
pub async fn checkout<M: Billable>(
    model: &M,
    plan: &str,
    options: CheckoutOptions,
) -> laravel::Result<CheckoutSession> {
    let config = config();
    let provider = options.provider.unwrap_or(config.provider);
    let owner = BillableRef::of(model);
    let kind = options
        .r#type
        .clone()
        .filter(|kind| !kind.is_empty())
        .unwrap_or_else(|| DEFAULT_TYPE.to_owned());

    let mut params = SubscriptionParams {
        customer_id: None,
        plan: plan.to_owned(),
        quantity: options.quantity.unwrap_or(1).max(1),
        trial_days: options.trial_days,
        total_count: options.total_count,
        success_url: options.success_url.clone(),
        cancel_url: options.cancel_url.clone(),
        metadata: metadata_for(&owner, &options.metadata, Some(&kind)),
    };
    if provider == Provider::Stripe {
        let customer = ensure_customer(
            &config,
            model,
            CustomerOptions {
                provider: Some(provider),
                email: options.email.clone(),
                name: options.name.clone(),
                metadata: BTreeMap::new(),
            },
        )
        .await?;
        params.customer_id = Some(customer.provider_customer_id);
    }

    let session = provider::subscription_checkout(&config, provider, params).await?;
    if let Some(remote) = session.subscription.clone() {
        sync::sync(&config, remote, Some(owner), Some(&kind)).await?;
    }

    Ok(session)
}

/// Starts a hosted checkout for a one-off payment: a Stripe Checkout Session in payment mode, or
/// a Razorpay payment link. The webhook dispatches [`PaymentSucceeded`] once the customer pays.
///
/// [`PaymentSucceeded`]: crate::PaymentSucceeded
///
/// # Errors
///
/// Fails when the provider isn't configured or refuses, or when a query fails.
pub async fn charge<M: Billable>(model: &M, options: ChargeOptions) -> laravel::Result<CheckoutSession> {
    let config = config();
    let provider = options.provider.unwrap_or(config.provider);
    let owner = BillableRef::of(model);
    let mut params = PaymentParams {
        customer_id: None,
        email: options.email.clone().or_else(|| model.billing_email()),
        name: options.name.clone().or_else(|| model.billing_name()),
        amount: options.amount,
        currency: options.currency.clone().unwrap_or_else(|| config.currency()),
        description: options.description.clone(),
        price: options.price.clone(),
        quantity: options.quantity.unwrap_or(1).max(1),
        success_url: options.success_url.clone(),
        cancel_url: options.cancel_url.clone(),
        metadata: metadata_for(&owner, &options.metadata, None),
    };
    if provider == Provider::Stripe {
        let customer = ensure_customer(
            &config,
            model,
            CustomerOptions {
                provider: Some(provider),
                email: options.email,
                name: options.name,
                metadata: BTreeMap::new(),
            },
        )
        .await?;
        params.customer_id = Some(customer.provider_customer_id);
    }

    provider::payment_checkout(&config, provider, params).await
}

/// The URL of the provider's customer portal, where `model` manages its payment methods,
/// invoices, and subscriptions, and from which it returns to `return_url`.
///
/// # Errors
///
/// Fails with [`BillingError::Unsupported`] on Razorpay, which has no portal, with
/// [`BillingError::NoCustomer`] when `model` isn't a customer yet, or when Stripe refuses.
pub async fn portal_url<M: Billable>(model: &M, return_url: Option<&str>) -> laravel::Result<String> {
    let config = config();
    if config.provider != Provider::Stripe {
        return Err(BillingError::Unsupported {
            provider: config.provider,
            operation: "a customer portal",
        }
        .into());
    }
    let customer = stored_customer(&config, &BillableRef::of(model), Provider::Stripe)
        .await?
        .ok_or(BillingError::NoCustomer(Provider::Stripe))?;

    crate::stripe::portal_url(&config, &customer.provider_customer_id, return_url).await
}

/// All of `model`'s subscriptions, newest first.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn subscriptions<M: Billable>(model: &M) -> laravel::Result<Vec<Subscription>> {
    let config = config();
    let owner = BillableRef::of(model);
    db::table(SUBSCRIPTIONS)
        .filter(col("billable_type").eq(owner.morph.clone()))
        .filter(col("billable_id").eq(owner.bind(config.key_type)?))
        .order_by(col("id").desc())
        .get::<Subscription>()
        .await
}

/// `model`'s newest subscription of type `kind` ([`DEFAULT_TYPE`] when empty), if it has one.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn subscription<M: Billable>(model: &M, kind: &str) -> laravel::Result<Option<Subscription>> {
    let config = config();
    let owner = BillableRef::of(model);
    db::table(SUBSCRIPTIONS)
        .filter(col("billable_type").eq(owner.morph.clone()))
        .filter(col("billable_id").eq(owner.bind(config.key_type)?))
        .filter(col("type").eq(kind_or_default(kind).to_owned()))
        .order_by(col("id").desc())
        .first::<Subscription>()
        .await
}

/// `model`'s newest subscription of type `kind`.
///
/// # Errors
///
/// Fails with [`BillingError::NoSubscription`] when it has none, or when the query fails.
pub async fn find_subscription<M: Billable>(model: &M, kind: &str) -> laravel::Result<Subscription> {
    subscription(model, kind)
        .await?
        .ok_or_else(|| BillingError::NoSubscription(kind_or_default(kind).to_owned()).into())
}

/// Whether `model` has a valid subscription of type `kind` (active, on its trial, or on its grace
/// period), and, when `plans` isn't empty, whether it's on one of them.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn subscribed<M: Billable>(model: &M, kind: &str, plans: &[&str]) -> laravel::Result<bool> {
    Ok(subscription(model, kind)
        .await?
        .is_some_and(|sub| sub.valid() && (plans.is_empty() || sub.has_plan(plans.iter().copied()))))
}

/// Whether `model`'s subscription of type `kind` is on its trial.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn on_trial<M: Billable>(model: &M, kind: &str) -> laravel::Result<bool> {
    Ok(subscription(model, kind).await?.is_some_and(|sub| sub.on_trial()))
}

/// Whether `model`'s subscription of type `kind` was cancelled but hasn't ended.
///
/// # Errors
///
/// Fails when the query fails.
pub async fn on_grace_period<M: Billable>(model: &M, kind: &str) -> laravel::Result<bool> {
    Ok(subscription(model, kind)
        .await?
        .is_some_and(|sub| sub.on_grace_period()))
}

/// Applies a provider call to `model`'s subscription and stores the result.
async fn change<M: Billable>(
    model: &M,
    kind: &str,
    call: impl AsyncFnOnce(&BillingConfig, Provider, &Subscription) -> laravel::Result<RemoteSubscription>,
) -> laravel::Result<Subscription> {
    let config = config();
    let subscription = find_subscription(model, kind).await?;
    let provider: Provider = subscription
        .provider
        .parse()
        .map_err(|error: crate::config::UnknownProvider| laravel::Error::msg(error.to_string()))?;
    let remote = call(&config, provider, &subscription).await?;

    sync::sync(&config, remote, None, None)
        .await?
        .ok_or_else(|| BillingError::NoSubscription(kind_or_default(kind).to_owned()).into())
}

/// Cancels `model`'s subscription of type `kind` at the end of its billing period (or trial).
/// Until then it's on its grace period and still valid.
///
/// # Errors
///
/// Fails when it has no such subscription, or when the provider refuses.
pub async fn cancel<M: Billable>(model: &M, kind: &str) -> laravel::Result<Subscription> {
    change(model, kind, async |config, provider, subscription| {
        let mut remote =
            provider::cancel_at_period_end(config, provider, &subscription.provider_subscription_id).await?;
        if remote.ends_at.is_none() && subscription.on_trial() {
            remote.ends_at = subscription.trial_ends_at;
            remote.ends_at_unknown = false;
        }
        Ok(remote)
    })
    .await
}

/// Cancels `model`'s subscription of type `kind` at once.
///
/// # Errors
///
/// Fails when it has no such subscription, or when the provider refuses.
pub async fn cancel_now<M: Billable>(model: &M, kind: &str) -> laravel::Result<Subscription> {
    change(model, kind, async |config, provider, subscription| {
        let mut remote = provider::cancel_now(config, provider, &subscription.provider_subscription_id).await?;
        remote.status = status::CANCELED.to_owned();
        if remote.ends_at.is_none() {
            remote.ends_at = Some(laravel::now().timestamp());
        }
        Ok(remote)
    })
    .await
}

/// Undoes [`cancel`] while the subscription is on its grace period. Stripe only.
///
/// # Errors
///
/// Fails with [`BillingError::NotOnGracePeriod`] for a subscription that isn't on its grace
/// period, [`BillingError::Unsupported`] on Razorpay, or when the provider refuses.
pub async fn resume<M: Billable>(model: &M, kind: &str) -> laravel::Result<Subscription> {
    change(model, kind, async |config, provider, subscription| {
        if !subscription.on_grace_period() {
            return Err(BillingError::NotOnGracePeriod.into());
        }
        let mut remote = provider::resume(config, provider, &subscription.provider_subscription_id).await?;
        remote.ends_at_unknown = false;
        Ok(remote)
    })
    .await
}

/// Moves `model`'s subscription of type `kind` to `plan`, prorating when `prorate` is set.
/// Stripe only.
///
/// # Errors
///
/// Fails with [`BillingError::Unsupported`] on Razorpay, or when the provider refuses.
pub async fn swap<M: Billable>(model: &M, kind: &str, plan: &str, prorate: bool) -> laravel::Result<Subscription> {
    change(model, kind, async |config, provider, subscription| {
        provider::swap(config, provider, &subscription.provider_subscription_id, plan, prorate).await
    })
    .await
}

/// Fetches the subscription `id` from `provider` and stores it, as a webhook would. Returns
/// `None` when it belongs to no known billable.
///
/// # Errors
///
/// Fails when the provider refuses, or when a query fails.
pub async fn sync_subscription(provider: Provider, id: &str) -> laravel::Result<Option<Subscription>> {
    let config = config();
    let remote = provider::fetch(&config, provider, id).await?;

    sync::sync(&config, remote, None, None).await
}
