//! Storing what the provider reports in `billing_subscriptions`, and finding the billable behind
//! a provider's objects.

use std::collections::BTreeMap;

use laravel::db::{self, Values, col};
use laravel::event::dispatch;

use crate::config::{BillingConfig, Provider};
use crate::events::{SubscriptionCancelled, SubscriptionCreated, SubscriptionUpdated};
use crate::models::{BillableRef, CUSTOMERS, Customer, DEFAULT_TYPE, SUBSCRIPTIONS, Subscription, status};
use crate::provider::RemoteSubscription;

/// The metadata key (Stripe metadata, Razorpay notes) that holds the billable's morph name.
pub const METADATA_BILLABLE_TYPE: &str = "billable_type";
/// The metadata key that holds the billable's key.
pub const METADATA_BILLABLE_ID: &str = "billable_id";
/// The metadata key that holds the subscription's type.
pub const METADATA_SUBSCRIPTION_TYPE: &str = "subscription_type";

/// `extra` with the billable's reference (and the subscription's type) added.
pub(crate) fn metadata_for(
    owner: &BillableRef,
    extra: &BTreeMap<String, String>,
    kind: Option<&str>,
) -> BTreeMap<String, String> {
    let mut metadata = extra.clone();
    metadata.insert(METADATA_BILLABLE_TYPE.to_owned(), owner.morph.clone());
    metadata.insert(METADATA_BILLABLE_ID.to_owned(), owner.key.clone());
    if let Some(kind) = kind {
        metadata.insert(METADATA_SUBSCRIPTION_TYPE.to_owned(), kind.to_owned());
    }
    metadata
}

/// The stored subscription `id` of `provider`.
pub(crate) async fn stored(provider: Provider, id: &str) -> laravel::Result<Option<Subscription>> {
    db::table(SUBSCRIPTIONS)
        .filter(col("provider").eq(provider.as_str()))
        .filter(col("provider_subscription_id").eq(id.to_owned()))
        .first::<Subscription>()
        .await
}

/// The billable behind a provider's objects: from their metadata, then from the customer, then
/// from the subscription.
pub(crate) async fn owner_of(
    provider: Provider,
    metadata: &BTreeMap<String, String>,
    customer_id: Option<&str>,
    subscription_id: Option<&str>,
) -> laravel::Result<Option<BillableRef>> {
    let text = |key: &str| metadata.get(key).map(String::as_str).unwrap_or_default();
    if let Some(owner) = BillableRef::new(text(METADATA_BILLABLE_TYPE), text(METADATA_BILLABLE_ID)) {
        return Ok(Some(owner));
    }
    if let Some(customer_id) = customer_id {
        let customer = db::table(CUSTOMERS)
            .filter(col("provider").eq(provider.as_str()))
            .filter(col("provider_customer_id").eq(customer_id.to_owned()))
            .first::<Customer>()
            .await?;
        if let Some(customer) = customer {
            return Ok(BillableRef::new(&customer.billable_type, &customer.billable_id));
        }
    }
    if let Some(subscription_id) = subscription_id
        && let Some(subscription) = stored(provider, subscription_id).await?
    {
        return Ok(subscription.billable());
    }

    Ok(None)
}

/// Stores `remote` and dispatches [`SubscriptionCreated`], [`SubscriptionUpdated`], or
/// [`SubscriptionCancelled`]. A new row belongs to `owner`, or to the billable that the
/// subscription's metadata or customer names; `None` when there's none, such as a subscription
/// created in the provider's dashboard.
pub(crate) async fn sync(
    config: &BillingConfig,
    remote: RemoteSubscription,
    owner: Option<BillableRef>,
    kind: Option<&str>,
) -> laravel::Result<Option<Subscription>> {
    for _ in 0..2 {
        let existing = stored(remote.provider, &remote.id).await?;

        let mut ends_at = remote.ends_at;
        let mut trial_ends_at = remote.trial_ends_at;
        if let Some(existing) = &existing {
            if ends_at.is_none() && remote.ends_at_unknown {
                ends_at = existing.ends_at;
            }
            if trial_ends_at.is_none() && remote.provider == Provider::Razorpay {
                // Razorpay's entity only shows the trial while it waits to start.
                trial_ends_at = existing.trial_ends_at;
            }
        }
        if remote.status == status::CANCELED && ends_at.is_none() {
            ends_at = existing
                .as_ref()
                .and_then(|existing| existing.ends_at)
                .or_else(|| Some(laravel::now().timestamp()));
        }
        let plan = if remote.plan.is_empty() {
            existing
                .as_ref()
                .map(|e| e.provider_plan_id.clone())
                .unwrap_or_default()
        } else {
            remote.plan.clone()
        };
        let now = laravel::now().timestamp();
        let values = Values::new()
            .set("provider_plan_id", plan)
            .set("status", remote.status.clone())
            .set("quantity", remote.quantity.max(1))
            .set("trial_ends_at", trial_ends_at)
            .set("ends_at", ends_at)
            .set("updated_at", now);

        if let Some(previous) = existing {
            if let Some(owner) = previous.billable() {
                remember_customer(config, &owner, remote.provider, remote.customer_id.as_deref()).await?;
            }
            let changed = previous.status != remote.status
                || previous.provider_plan_id != values_plan(&remote, &previous)
                || previous.quantity != remote.quantity.max(1)
                || previous.trial_ends_at != trial_ends_at
                || previous.ends_at != ends_at;
            if !changed {
                return Ok(Some(previous));
            }
            db::table(SUBSCRIPTIONS)
                .filter(col("id").eq(previous.id))
                .update(values)
                .await?;
            let Some(subscription) = stored(remote.provider, &remote.id).await? else {
                return Ok(None);
            };
            if !previous.canceled() && subscription.canceled() {
                dispatch(SubscriptionCancelled {
                    subscription: subscription.clone(),
                })
                .await?;
            } else {
                dispatch(SubscriptionUpdated {
                    subscription: subscription.clone(),
                    previous,
                })
                .await?;
            }
            return Ok(Some(subscription));
        }

        let owner = match owner.clone() {
            Some(owner) => owner,
            None => match owner_of(remote.provider, &remote.metadata, remote.customer_id.as_deref(), None).await? {
                Some(owner) => owner,
                None => return Ok(None),
            },
        };
        let kind = kind
            .map(str::to_owned)
            .or_else(|| remote.metadata.get(METADATA_SUBSCRIPTION_TYPE).cloned())
            .filter(|kind| !kind.is_empty())
            .unwrap_or_else(|| DEFAULT_TYPE.to_owned());
        let row = values
            .set("billable_type", owner.morph.clone())
            .set("billable_id", owner.bind(config.key_type)?)
            .set("provider", remote.provider.as_str())
            .set("type", kind)
            .set("provider_subscription_id", remote.id.clone())
            .set("created_at", now);

        // In a transaction (as webhooks run), the insert gets a savepoint of its own, so a unique
        // violation leaves the transaction usable.
        let inserted = db::transaction(async move |_tx| db::table(SUBSCRIPTIONS).insert_get_id(row, "id").await).await;
        match inserted {
            // A webhook for the same subscription stored it first: update that row instead.
            Err(error) if db::is_unique_violation(&error) => continue,
            Err(error) => return Err(error),
            Ok(_) => {}
        }
        remember_customer(config, &owner, remote.provider, remote.customer_id.as_deref()).await?;
        let Some(subscription) = stored(remote.provider, &remote.id).await? else {
            return Ok(None);
        };
        dispatch(SubscriptionCreated {
            subscription: subscription.clone(),
        })
        .await?;
        return Ok(Some(subscription));
    }

    Ok(None)
}

fn values_plan(remote: &RemoteSubscription, previous: &Subscription) -> String {
    if remote.plan.is_empty() {
        previous.provider_plan_id.clone()
    } else {
        remote.plan.clone()
    }
}

/// Stores the provider's customer of `owner`, unless `owner` already has one there.
pub(crate) async fn remember_customer(
    config: &BillingConfig,
    owner: &BillableRef,
    provider: Provider,
    customer_id: Option<&str>,
) -> laravel::Result<()> {
    let Some(customer_id) = customer_id.filter(|id| !id.is_empty()) else {
        return Ok(());
    };
    let now = laravel::now().timestamp();
    db::table(CUSTOMERS)
        .insert_or_ignore(
            Values::new()
                .set("billable_type", owner.morph.clone())
                .set("billable_id", owner.bind(config.key_type)?)
                .set("provider", provider.as_str())
                .set("provider_customer_id", customer_id.to_owned())
                .set("created_at", now)
                .set("updated_at", now),
        )
        .await?;

    Ok(())
}
