use laravel::db::Transaction;
use laravel::db::schema::Blueprint;

use crate::{BillingConfig, KeyType};

/// Creates `billing_customers`, `billing_subscriptions`, and `billing_webhook_events`, with
/// `billable_id` columns of the type `BILLING_KEY_TYPE` names. The names and columns match the Go
/// package's migration, so both stacks can share one database.
pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    let key_type = laravel::config().section::<BillingConfig>().key_type;

    tx.schema()
        .create("billing_customers", |table| {
            table.id();
            table.string("billable_type");
            billable_key(table, key_type);
            table.string("provider");
            table.string("provider_customer_id");
            table.string("email").nullable();
            table.timestamps();

            table.unique(["billable_type", "billable_id", "provider"]);
            table.unique(["provider", "provider_customer_id"]);
        })
        .await?;

    tx.schema()
        .create("billing_subscriptions", |table| {
            table.id();
            table.string("billable_type");
            billable_key(table, key_type);
            table.string("provider");
            table.string("type");
            table.string("provider_subscription_id");
            table.string("provider_plan_id");
            table.string("status");
            table.big_integer("quantity").default(1);
            table.timestamp("trial_ends_at").nullable();
            table.timestamp("ends_at").nullable();
            table.timestamps();

            table.unique(["provider", "provider_subscription_id"]);
            table.index(["billable_id", "billable_type", "type"]);
        })
        .await?;

    tx.schema()
        .create("billing_webhook_events", |table| {
            table.id();
            table.string("provider");
            table.string("event_id");
            table.string("type");
            table.timestamp("created_at").nullable();

            table.unique(["provider", "event_id"]);
        })
        .await
}

fn billable_key(table: &mut Blueprint, key_type: KeyType) {
    match key_type {
        KeyType::Int => {
            table.big_integer("billable_id");
        }
        KeyType::Uuid => {
            table.uuid("billable_id");
        }
        KeyType::String => {
            table.string("billable_id");
        }
    }
}
