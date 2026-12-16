//! The middleware that requires a subscription.

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use laravel::auth::Authenticatable;
use laravel::http::{IntoResponse, Middleware, Next, Redirect, Request, Response};

use crate::billable::{Billable, subscribed};
use crate::error::BillingError;

/// Lets through only logged-in users of type `U` with a valid subscription, and, when plans are
/// given, on one of them. Guests get a `401`. Other users are redirected to the path that
/// [`redirect_to`](Self::redirect_to) set, unless the request expects JSON, and get
/// [`BillingError::SubscriptionRequired`] (`402`) otherwise:
///
/// ```no_run
/// use crenspire_billing::RequireSubscription;
/// # use laravel::routing::Router;
/// # use laravel::model::model;
/// # #[model] #[derive(laravel::auth::Authenticatable)] pub struct User { pub id: u64, #[serde(skip)] pub password: laravel::hash::PasswordHash, #[serde(skip)] pub remember_token: Option<laravel::auth::RememberToken> }
/// # impl crenspire_billing::Billable for User {}
/// # async fn dashboard() {}
///
/// # fn routes(route: &mut Router) {
/// route.middleware(RequireSubscription::<User>::new().redirect_to("/pricing")).group(|route| {
///     route.get("/dashboard", dashboard);
/// });
/// # }
/// ```
pub struct RequireSubscription<U> {
    kind: Arc<str>,
    plans: Arc<[String]>,
    redirect: Option<Arc<str>>,
    user: PhantomData<fn() -> U>,
}

impl<U> RequireSubscription<U> {
    /// Requires a valid subscription of the default type.
    #[must_use]
    pub fn new() -> Self {
        Self {
            kind: Arc::from(""),
            plans: Arc::from([]),
            redirect: None,
            user: PhantomData,
        }
    }

    /// Requires a subscription of type `kind` instead.
    #[must_use]
    pub fn of_type(mut self, kind: impl Into<Arc<str>>) -> Self {
        self.kind = kind.into();
        self
    }

    /// Requires the subscription to be on one of `plans` (Stripe price IDs or Razorpay plan IDs).
    #[must_use]
    pub fn plans<I: IntoIterator<Item = S>, S: Into<String>>(mut self, plans: I) -> Self {
        self.plans = plans.into_iter().map(Into::into).collect();
        self
    }

    /// Redirects users without a subscription to `path`, such as your pricing page.
    #[must_use]
    pub fn redirect_to(mut self, path: impl Into<Arc<str>>) -> Self {
        self.redirect = Some(path.into());
        self
    }
}

impl<U> Default for RequireSubscription<U> {
    fn default() -> Self {
        Self::new()
    }
}

impl<U> Clone for RequireSubscription<U> {
    fn clone(&self) -> Self {
        Self {
            kind: self.kind.clone(),
            plans: self.plans.clone(),
            redirect: self.redirect.clone(),
            user: PhantomData,
        }
    }
}

impl<U> fmt::Debug for RequireSubscription<U> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequireSubscription")
            .field("type", &self.kind)
            .field("plans", &self.plans)
            .field("redirect", &self.redirect)
            .finish()
    }
}

impl<U: Authenticatable + Billable + 'static> Middleware for RequireSubscription<U> {
    async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
        let Some(user) = request.user::<U>().await? else {
            return Err(laravel::abort(401));
        };
        let plans: Vec<&str> = self.plans.iter().map(String::as_str).collect();
        if subscribed(&user, &self.kind, &plans).await? {
            return Ok(next.run(request).await);
        }
        match &self.redirect {
            Some(path) if !request.expects_json() => Ok(Redirect::to(path.to_string()).into_response()),
            _ => Err(BillingError::SubscriptionRequired.into()),
        }
    }
}
