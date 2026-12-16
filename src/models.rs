//! The rows of `billing_customers` and `billing_subscriptions`, and references to billables.

use std::fmt;

use laravel::db::{FromRow, Row, Value};
use laravel::model::Model;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};

use crate::config::KeyType;
use crate::error::BillingError;

/// The table of customers.
pub const CUSTOMERS: &str = "billing_customers";
/// The table of subscriptions.
pub const SUBSCRIPTIONS: &str = "billing_subscriptions";
/// The table of handled webhooks.
pub const WEBHOOK_EVENTS: &str = "billing_webhook_events";

/// The provider-neutral statuses a subscription's `status` column holds.
pub mod status {
    /// Paid up.
    pub const ACTIVE: &str = "active";
    /// In its trial.
    pub const TRIALING: &str = "trialing";
    /// The latest payment failed and is being retried.
    pub const PAST_DUE: &str = "past_due";
    /// Payments failed for good, or the provider halted the subscription.
    pub const UNPAID: &str = "unpaid";
    /// The first payment (or mandate) hasn't gone through yet.
    pub const INCOMPLETE: &str = "incomplete";
    /// The first payment never went through.
    pub const INCOMPLETE_EXPIRED: &str = "incomplete_expired";
    /// Paused.
    pub const PAUSED: &str = "paused";
    /// Ended.
    pub const CANCELED: &str = "canceled";
}

/// The type of a subscription when none is given, as in Cashier.
pub const DEFAULT_TYPE: &str = "default";

/// A reference to a billable model: its morph name and its key as text, as the `billable_type`
/// and `billable_id` columns store them.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BillableRef {
    /// The model's morph name, such as `user`.
    pub morph: String,
    /// The model's key, as text.
    pub key: String,
}

impl BillableRef {
    /// The reference to `model`.
    #[must_use]
    pub fn of<M: Model>(model: &M) -> Self {
        Self {
            morph: M::META.morph.to_owned(),
            key: M::META.key.get(model).to_string(),
        }
    }

    /// The reference with the morph name `morph` and the key `key`, or `None` when either is
    /// empty.
    #[must_use]
    pub fn new(morph: &str, key: &str) -> Option<Self> {
        (!morph.is_empty() && !key.is_empty()).then(|| Self {
            morph: morph.to_owned(),
            key: key.to_owned(),
        })
    }

    /// The key as a value for a `billable_id` column of `key_type`.
    pub(crate) fn bind(&self, key_type: KeyType) -> Result<Value<'static>, BillingError> {
        let invalid = || BillingError::InvalidKey {
            morph: self.morph.clone(),
            key: self.key.clone(),
            key_type,
        };
        Ok(match key_type {
            KeyType::Int => Value::BigInteger(Some(self.key.parse::<i64>().map_err(|_| invalid())?)),
            KeyType::Uuid => Value::Uuid(Some(self.key.parse::<Uuid>().map_err(|_| invalid())?)),
            KeyType::String => Value::Text(Some(self.key.clone().into())),
        })
    }
}

impl fmt::Display for BillableRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.morph, self.key)
    }
}

/// A billable's customer at a provider, a row of `billing_customers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Customer {
    /// The row's key.
    pub id: i64,
    /// The billable model's morph name.
    pub billable_type: String,
    /// The billable model's key, as text.
    pub billable_id: String,
    /// `stripe` or `razorpay`.
    pub provider: String,
    /// The provider's ID, such as `cus_...` or `cust_...`.
    pub provider_customer_id: String,
    /// The customer's email, if known.
    pub email: Option<String>,
    /// When the row was added.
    pub created_at: Option<Timestamp>,
    /// When the row last changed.
    pub updated_at: Option<Timestamp>,
}

impl FromRow for Customer {
    fn from_row(row: &Row) -> laravel::Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            billable_type: row.try_get("billable_type")?,
            billable_id: key(row)?,
            provider: row.try_get("provider")?,
            provider_customer_id: row.try_get("provider_customer_id")?,
            email: row.try_get("email")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }
}

/// A billable's subscription, a row of `billing_subscriptions`, kept in step with the provider by
/// its webhooks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Subscription {
    /// The row's key.
    pub id: i64,
    /// The billable model's morph name.
    pub billable_type: String,
    /// The billable model's key, as text.
    pub billable_id: String,
    /// `stripe` or `razorpay`.
    pub provider: String,
    /// Names the subscription among the billable's, such as `default`.
    pub r#type: String,
    /// The provider's ID, such as `sub_...`.
    pub provider_subscription_id: String,
    /// The Stripe price ID or Razorpay plan ID.
    pub provider_plan_id: String,
    /// One of the [`status`] constants.
    pub status: String,
    /// The number of seats.
    pub quantity: i64,
    /// When the trial ends, or `None` without a trial.
    pub trial_ends_at: Option<Timestamp>,
    /// When a cancelled subscription ends, or `None` when it isn't cancelled.
    pub ends_at: Option<Timestamp>,
    /// When the row was added.
    pub created_at: Option<Timestamp>,
    /// When the row last changed.
    pub updated_at: Option<Timestamp>,
}

impl FromRow for Subscription {
    fn from_row(row: &Row) -> laravel::Result<Self> {
        Ok(Self {
            id: row.try_get("id")?,
            billable_type: row.try_get("billable_type")?,
            billable_id: key(row)?,
            provider: row.try_get("provider")?,
            r#type: row.try_get("type")?,
            provider_subscription_id: row.try_get("provider_subscription_id")?,
            provider_plan_id: row.try_get("provider_plan_id")?,
            status: row.try_get("status")?,
            quantity: row.try_get("quantity")?,
            trial_ends_at: row.try_get("trial_ends_at")?,
            ends_at: row.try_get("ends_at")?,
            created_at: row.try_get("created_at")?,
            updated_at: row.try_get("updated_at")?,
        })
    }
}

/// The statuses in which a subscription isn't active, as in Cashier (which also treats
/// `past_due` as inactive by default).
const INACTIVE: [&str; 6] = [
    status::INCOMPLETE,
    status::INCOMPLETE_EXPIRED,
    status::PAST_DUE,
    status::UNPAID,
    status::PAUSED,
    status::CANCELED,
];

fn now() -> Timestamp {
    laravel::now().timestamp()
}

impl Subscription {
    /// Whether the subscription gives access: active, on its trial, or on its grace period.
    #[must_use]
    pub fn valid(&self) -> bool {
        self.active() || self.on_trial() || self.on_grace_period()
    }

    /// Whether the subscription is paid up and not ended. A cancelled subscription is active
    /// until its grace period ends.
    #[must_use]
    pub fn active(&self) -> bool {
        (self.ends_at.is_none() || self.on_grace_period()) && !INACTIVE.contains(&self.status.as_str())
    }

    /// Whether the trial hasn't ended.
    #[must_use]
    pub fn on_trial(&self) -> bool {
        self.trial_ends_at.is_some_and(|ends| now() < ends)
    }

    /// Whether the subscription had a trial that has ended.
    #[must_use]
    pub fn has_expired_trial(&self) -> bool {
        self.trial_ends_at.is_some_and(|ends| now() >= ends)
    }

    /// Whether the subscription was cancelled but hasn't ended yet.
    #[must_use]
    pub fn on_grace_period(&self) -> bool {
        self.ends_at.is_some_and(|ends| now() < ends)
    }

    /// Whether the subscription was cancelled, whether or not it has ended.
    #[must_use]
    pub fn canceled(&self) -> bool {
        self.ends_at.is_some() || self.status == status::CANCELED
    }

    /// Whether the subscription was cancelled and its grace period is over.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.canceled() && !self.on_grace_period()
    }

    /// Whether the subscription is neither on its trial nor cancelled.
    #[must_use]
    pub fn recurring(&self) -> bool {
        !self.on_trial() && !self.canceled()
    }

    /// Whether the latest payment failed.
    #[must_use]
    pub fn past_due(&self) -> bool {
        self.status == status::PAST_DUE
    }

    /// Whether the first payment hasn't gone through.
    #[must_use]
    pub fn incomplete(&self) -> bool {
        self.status == status::INCOMPLETE
    }

    /// Whether the subscription is on one of `plans`.
    #[must_use]
    pub fn has_plan<'a>(&self, plans: impl IntoIterator<Item = &'a str>) -> bool {
        plans.into_iter().any(|plan| plan == self.provider_plan_id)
    }

    /// The billable model the subscription belongs to.
    #[must_use]
    pub fn billable(&self) -> Option<BillableRef> {
        BillableRef::new(&self.billable_type, &self.billable_id)
    }
}

/// Reads `billable_id` as text, whichever type `BILLING_KEY_TYPE` created it with.
fn key(row: &Row) -> laravel::Result<String> {
    if let Ok(key) = row.try_get::<i64>("billable_id") {
        return Ok(key.to_string());
    }
    if let Ok(key) = row.try_get::<Uuid>("billable_id") {
        return Ok(key.to_string());
    }

    row.try_get("billable_id")
}
