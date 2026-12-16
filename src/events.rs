//! The events the package dispatches.

use laravel::event::Event;

use crate::models::{BillableRef, Subscription};
use crate::provider::{Payment, WebhookEvent};

/// A subscription row was added, by a webhook or (for Razorpay, whose checkout creates the
/// subscription) by [`checkout`](crate::checkout). It may still be incomplete: check
/// [`Subscription::valid`] before giving access.
#[derive(Debug, Clone, Event)]
pub struct SubscriptionCreated {
    /// The stored subscription.
    pub subscription: Subscription,
}

/// A subscription's status, plan, quantity, trial, or end changed, other than by being cancelled.
#[derive(Debug, Clone, Event)]
pub struct SubscriptionUpdated {
    /// The subscription after the change.
    pub subscription: Subscription,
    /// The subscription before the change.
    pub previous: Subscription,
}

/// A subscription was cancelled, at the end of its period (it is then on its grace period) or at
/// once.
#[derive(Debug, Clone, Event)]
pub struct SubscriptionCancelled {
    /// The cancelled subscription.
    pub subscription: Subscription,
}

/// A webhook reported a successful payment: a renewal, or a one-off [`charge`](crate::charge).
#[derive(Debug, Clone, Event)]
pub struct PaymentSucceeded {
    /// The payment.
    pub payment: Payment,
    /// The billable that paid, when the package could tell.
    pub billable: Option<BillableRef>,
}

/// A webhook reported a failed payment.
#[derive(Debug, Clone, Event)]
pub struct PaymentFailed {
    /// The payment.
    pub payment: Payment,
    /// The billable whose payment failed, when the package could tell.
    pub billable: Option<BillableRef>,
}

/// Every verified webhook, after the package handled it, including events it doesn't act on, so
/// your listeners may handle those from [`WebhookEvent::payload`].
#[derive(Debug, Clone, Event)]
pub struct WebhookHandled {
    /// The webhook.
    pub event: WebhookEvent,
}
