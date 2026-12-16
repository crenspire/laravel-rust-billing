//! The package's errors.

use laravel::errors::Status;

use crate::config::{KeyType, Provider};

/// What can go wrong when billing. Each variant answers with the status it names when a handler
/// returns it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error, Status)]
#[non_exhaustive]
pub enum BillingError {
    /// A provider was used without a setting it needs, such as `STRIPE_SECRET`. `500`.
    #[error("{setting} is not set, so {provider} can't be used")]
    #[status(500)]
    NotConfigured {
        /// The provider.
        provider: Provider,
        /// The missing variable.
        setting: &'static str,
    },
    /// The provider doesn't offer the operation, such as the customer portal on Razorpay. `501`.
    #[error("{provider} doesn't support {operation}")]
    #[status(501)]
    Unsupported {
        /// The provider.
        provider: Provider,
        /// What was asked for.
        operation: &'static str,
    },
    /// The provider answered an API call with an error. `502`.
    #[error("{provider} answered {status}: {code} {message}")]
    #[status(502)]
    Provider {
        /// The provider.
        provider: Provider,
        /// The HTTP status of the answer.
        status: u16,
        /// The provider's error code, if it gave one.
        code: String,
        /// The provider's description of the error.
        message: String,
    },
    /// The billable isn't a customer at the provider yet. `404`.
    #[error("the billable isn't a {0} customer yet: create one with crenspire_billing::create_customer")]
    #[status(404)]
    NoCustomer(Provider),
    /// The billable has no subscription of the type. `404`.
    #[error("the billable has no `{0}` subscription")]
    #[status(404)]
    NoSubscription(String),
    /// Only a subscription on its grace period can be resumed. `409`.
    #[error("only a subscription on its grace period can be resumed")]
    #[status(409)]
    NotOnGracePeriod,
    /// The route needs a valid subscription. `402`.
    #[error("A subscription is required.")]
    #[status(402)]
    SubscriptionRequired,
    /// A webhook's signature doesn't match its body, or its timestamp is too old. `400`.
    #[error("the webhook's signature is invalid")]
    #[status(400)]
    InvalidSignature,
    /// A verified webhook's body isn't an event the package can read. `400`.
    #[error("the webhook's body isn't an event the package can read")]
    #[status(400)]
    InvalidPayload,
    /// A model's key can't be stored in a `billable_id` column of the configured type. `500`.
    #[error("the key `{key}` of `{morph}` can't be stored as {key_type}: set BILLING_KEY_TYPE to match your keys")]
    #[status(500)]
    InvalidKey {
        /// The model's morph name.
        morph: String,
        /// The key, as text.
        key: String,
        /// The configured key type.
        key_type: KeyType,
    },
}
