//! The package's settings, read from `BILLING_*`, `STRIPE_*`, and `RAZORPAY_*` variables.

use std::fmt;
use std::str::FromStr;

use laravel::config::Section;

/// Stripe's API URL.
pub const STRIPE_API: &str = "https://api.stripe.com/v1";

/// Razorpay's API URL.
pub const RAZORPAY_API: &str = "https://api.razorpay.com/v1";

/// The package's settings. The variable names match the Go package's.
///
/// Change any field in `src/app.rs` with `config.section_mut::<BillingConfig>()` inside
/// `with_config`.
#[derive(Debug, Clone, Section)]
pub struct BillingConfig {
    /// The provider that new customers, checkouts, and charges use.
    #[env("BILLING_PROVIDER", default = Provider::Stripe)]
    pub provider: Provider,
    /// The lowercase ISO code of one-off charges. Unless set, `inr` for Razorpay and `usd` for
    /// Stripe; read it with [`currency`](Self::currency).
    #[env("BILLING_CURRENCY")]
    pub currency: Option<String>,
    /// The type of the `billable_id` columns. Set it before the migrations first run.
    #[env("BILLING_KEY_TYPE", default = KeyType::Int)]
    pub key_type: KeyType,
    /// Whether to register the webhook routes.
    #[env("BILLING_WEBHOOKS", default = true)]
    pub webhooks: bool,
    /// Stripe's publishable key (`pk_...`), for your own front end.
    #[env("STRIPE_KEY")]
    pub stripe_key: Option<String>,
    /// Stripe's secret key (`sk_...` or `rk_...`).
    #[env("STRIPE_SECRET")]
    pub stripe_secret: Option<String>,
    /// The signing secret (`whsec_...`) of the Stripe webhook endpoint.
    #[env("STRIPE_WEBHOOK_SECRET")]
    pub stripe_webhook_secret: Option<String>,
    /// How many seconds a Stripe webhook's signed timestamp may be off.
    #[env("STRIPE_WEBHOOK_TOLERANCE", default = 300)]
    pub stripe_webhook_tolerance: u64,
    /// Pins the `Stripe-Version` header, such as `2025-03-31.basil`.
    #[env("STRIPE_API_VERSION")]
    pub stripe_api_version: Option<String>,
    /// Razorpay's key ID.
    #[env("RAZORPAY_KEY_ID")]
    pub razorpay_key_id: Option<String>,
    /// Razorpay's key secret.
    #[env("RAZORPAY_KEY_SECRET")]
    pub razorpay_key_secret: Option<String>,
    /// The secret of the Razorpay webhook.
    #[env("RAZORPAY_WEBHOOK_SECRET")]
    pub razorpay_webhook_secret: Option<String>,
    /// How many billing cycles a new Razorpay subscription runs for when the checkout doesn't
    /// say (Razorpay requires a `total_count`).
    #[env("RAZORPAY_TOTAL_COUNT", default = 120)]
    pub razorpay_total_count: u32,
    /// Stripe's API URL, [`STRIPE_API`] when empty. Set it in code, such as for a proxy.
    pub stripe_base_url: String,
    /// Razorpay's API URL, [`RAZORPAY_API`] when empty. Set it in code.
    pub razorpay_base_url: String,
}

impl BillingConfig {
    /// The currency of one-off charges: `BILLING_CURRENCY` in lower case, or the provider's
    /// default.
    #[must_use]
    pub fn currency(&self) -> String {
        match self.currency.as_deref().map(str::trim).filter(|c| !c.is_empty()) {
            Some(currency) => currency.to_ascii_lowercase(),
            None if self.provider == Provider::Razorpay => "inr".to_owned(),
            None => "usd".to_owned(),
        }
    }

    /// The settings that can't work, as messages that name their variables.
    #[must_use]
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        let currency = self.currency();
        if currency.len() != 3 || !currency.bytes().all(|b| b.is_ascii_lowercase()) {
            problems.push(format!(
                "the currency `{currency}` isn't a three-letter ISO code: set BILLING_CURRENCY to one, such as usd or inr"
            ));
        }
        if self
            .stripe_secret
            .as_deref()
            .is_some_and(|secret| secret.starts_with("pk_"))
        {
            problems.push(
                "STRIPE_SECRET holds a publishable key (pk_...): set it to your secret key and STRIPE_KEY to the publishable one"
                    .to_owned(),
            );
        }
        if self.stripe_webhook_tolerance == 0 {
            problems.push("STRIPE_WEBHOOK_TOLERANCE must be a positive number of seconds".to_owned());
        }
        if self.razorpay_total_count == 0 {
            problems.push("RAZORPAY_TOTAL_COUNT must be a positive number of billing cycles".to_owned());
        }
        problems
    }

    pub(crate) fn stripe_api(&self) -> &str {
        if self.stripe_base_url.is_empty() {
            STRIPE_API
        } else {
            &self.stripe_base_url
        }
    }

    pub(crate) fn razorpay_api(&self) -> &str {
        if self.razorpay_base_url.is_empty() {
            RAZORPAY_API
        } else {
            &self.razorpay_base_url
        }
    }
}

/// A payment provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Provider {
    /// Stripe. `BILLING_PROVIDER=stripe`.
    #[default]
    Stripe,
    /// Razorpay. `BILLING_PROVIDER=razorpay`.
    Razorpay,
}

impl Provider {
    /// The name the `provider` columns and `BILLING_PROVIDER` hold.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stripe => "stripe",
            Self::Razorpay => "razorpay",
        }
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The error for a provider name that isn't `stripe` or `razorpay`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` isn't stripe or razorpay")]
pub struct UnknownProvider(pub String);

impl FromStr for Provider {
    type Err = UnknownProvider;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "stripe" => Ok(Self::Stripe),
            "razorpay" => Ok(Self::Razorpay),
            _ => Err(UnknownProvider(value.to_owned())),
        }
    }
}

/// The column type of `billable_id`. Pick the one that matches your billable models' keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum KeyType {
    /// A big integer column. `BILLING_KEY_TYPE=int`.
    #[default]
    Int,
    /// A UUID column. `BILLING_KEY_TYPE=uuid`.
    Uuid,
    /// A string column, for ULIDs and other string keys. `BILLING_KEY_TYPE=string`.
    String,
}

impl KeyType {
    /// The name `BILLING_KEY_TYPE` takes.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Int => "int",
            Self::Uuid => "uuid",
            Self::String => "string",
        }
    }
}

impl fmt::Display for KeyType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The error for a key type that isn't `int`, `uuid`, or `string`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("`{0}` isn't one of int, uuid, or string")]
pub struct UnknownKeyType(pub String);

impl FromStr for KeyType {
    type Err = UnknownKeyType;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "int" | "integer" => Ok(Self::Int),
            "uuid" => Ok(Self::Uuid),
            "string" | "ulid" => Ok(Self::String),
            _ => Err(UnknownKeyType(value.to_owned())),
        }
    }
}
