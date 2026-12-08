//! What the store's half of the crate (Swift on Apple platforms, Java on
//! Android) answers, as JSON, read into the crate's types.
//!
//! A product is `{"id", "kind", "title", "description", "price",
//! "subscription"}`, a price `{"display", "micros", "currency"}`, a
//! subscription `{"group", "period", "offers"}`, an offer `{"id",
//! "base_plan", "phases"}`, a phase `{"price", "period", "cycles"}`, a
//! period `{"unit", "count"}`. A transaction is `{"id", "original_id",
//! "product", "quantity", "purchased_at", "expires_at", "revoked_at",
//! "pending", "finished", "auto_renewing", "account", "store"}`, times in
//! milliseconds since 1970, with `"jws"` and `"verified"` for the App Store
//! or `"token"`, `"json"` and `"signature"` for Google Play. A purchase's
//! outcome is `{"transaction"}` or `{"pending": true}`; a status
//! `{"product", "state", "will_renew", "expires_at", "transaction"}`.

#![cfg_attr(
    not(any(
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos"
    )),
    allow(dead_code)
)]

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use viso_common::{ServiceError, ServiceResult};

use crate::{
    Kind, Offer, Outcome, Period, Phase, Price, Product, Proof, State, Status, Subscription,
    Transaction, Unit,
};

// The kinds of answer the store's half gives.
pub(crate) const OK: i32 = 0;
pub(crate) const UNSUPPORTED: i32 = 1;
pub(crate) const CANCELLED: i32 = 2;
pub(crate) const DENIED: i32 = 4;

/// The answer of `kind` with `text`: on success, the JSON `read` reads;
/// otherwise the error, `text` the store's message.
pub(crate) fn answer<T>(
    kind: i32,
    text: &str,
    read: impl FnOnce(&Value) -> Option<T>,
) -> ServiceResult<T> {
    match kind {
        OK => serde_json::from_str::<Value>(text)
            .ok()
            .as_ref()
            .and_then(read)
            .ok_or_else(|| ServiceError::Failed(format!("the store answered `{text}`"))),
        UNSUPPORTED => Err(ServiceError::Unsupported),
        CANCELLED => Err(ServiceError::Cancelled),
        DENIED => Err(ServiceError::Denied),
        _ => Err(ServiceError::Failed(text.to_owned())),
    }
}

pub(crate) fn products(value: &Value) -> Option<Vec<Product>> {
    value.as_array()?.iter().map(product).collect()
}

pub(crate) fn transactions(value: &Value) -> Option<Vec<Transaction>> {
    value.as_array()?.iter().map(transaction).collect()
}

pub(crate) fn statuses(value: &Value) -> Option<Vec<Status>> {
    value.as_array()?.iter().map(status).collect()
}

pub(crate) fn outcome(value: &Value) -> Option<Outcome> {
    if value["pending"].as_bool() == Some(true) {
        return Some(Outcome::Pending);
    }
    transaction(&value["transaction"]).map(Outcome::Purchased)
}

fn product(value: &Value) -> Option<Product> {
    Some(Product {
        id: text(&value["id"])?,
        kind: kind(value["kind"].as_str()?)?,
        title: text(&value["title"]).unwrap_or_default(),
        description: text(&value["description"]).unwrap_or_default(),
        price: price(&value["price"])?,
        subscription: match &value["subscription"] {
            Value::Null => None,
            subscription => Some(Subscription {
                group: text(&subscription["group"]),
                period: period(&subscription["period"])?,
                offers: subscription["offers"]
                    .as_array()?
                    .iter()
                    .map(offer)
                    .collect::<Option<_>>()?,
            }),
        },
    })
}

fn price(value: &Value) -> Option<Price> {
    Some(Price {
        display: text(&value["display"]).unwrap_or_default(),
        micros: value["micros"].as_i64()?,
        currency: text(&value["currency"]).unwrap_or_default(),
    })
}

fn period(value: &Value) -> Option<Period> {
    Some(Period {
        unit: unit(value["unit"].as_str()?)?,
        count: u32::try_from(value["count"].as_u64()?).ok()?,
    })
}

fn offer(value: &Value) -> Option<Offer> {
    Some(Offer {
        id: text(&value["id"]),
        base_plan: text(&value["base_plan"]),
        phases: value["phases"]
            .as_array()?
            .iter()
            .map(|phase| {
                Some(Phase {
                    price: price(&phase["price"])?,
                    period: period(&phase["period"])?,
                    cycles: u32::try_from(phase["cycles"].as_u64().unwrap_or(0)).ok()?,
                })
            })
            .collect::<Option<_>>()?,
    })
}

pub(crate) fn transaction(value: &Value) -> Option<Transaction> {
    let proof = match value["store"].as_str()? {
        "app_store" => Proof::AppStore {
            jws: text(&value["jws"])?,
            verified: value["verified"].as_bool().unwrap_or(false),
        },
        "google_play" => Proof::GooglePlay {
            token: text(&value["token"])?,
            json: text(&value["json"]).unwrap_or_default(),
            signature: text(&value["signature"]).unwrap_or_default(),
        },
        _ => return None,
    };
    Some(Transaction {
        id: text(&value["id"])?,
        original_id: text(&value["original_id"]),
        product: text(&value["product"])?,
        quantity: u32::try_from(value["quantity"].as_u64().unwrap_or(1)).ok()?,
        purchased_at: time(&value["purchased_at"])?,
        expires_at: time(&value["expires_at"]),
        revoked_at: time(&value["revoked_at"]),
        pending: value["pending"].as_bool().unwrap_or(false),
        finished: value["finished"].as_bool().unwrap_or(false),
        auto_renewing: value["auto_renewing"].as_bool(),
        account: text(&value["account"]),
        proof,
    })
}

fn status(value: &Value) -> Option<Status> {
    Some(Status {
        product: text(&value["product"])?,
        state: state(value["state"].as_str()?)?,
        will_renew: value["will_renew"].as_bool().unwrap_or(false),
        expires_at: time(&value["expires_at"]),
        transaction: match &value["transaction"] {
            Value::Null => None,
            transaction => Some(self::transaction(transaction)?),
        },
    })
}

fn kind(name: &str) -> Option<Kind> {
    Some(match name {
        "consumable" => Kind::Consumable,
        "non_consumable" => Kind::NonConsumable,
        "one_time" => Kind::OneTime,
        "subscription" => Kind::Subscription,
        "non_renewing" => Kind::NonRenewing,
        _ => return None,
    })
}

fn unit(name: &str) -> Option<Unit> {
    Some(match name {
        "day" => Unit::Day,
        "week" => Unit::Week,
        "month" => Unit::Month,
        "year" => Unit::Year,
        _ => return None,
    })
}

fn state(name: &str) -> Option<State> {
    Some(match name {
        "active" => State::Active,
        "grace_period" => State::GracePeriod,
        "billing_retry" => State::BillingRetry,
        "expired" => State::Expired,
        "revoked" => State::Revoked,
        _ => return None,
    })
}

/// A string, `None` when absent, null or empty.
fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}

/// Milliseconds since 1970.
fn time(value: &Value) -> Option<SystemTime> {
    let millis = value.as_f64()?;
    (millis >= 0.0).then(|| UNIX_EPOCH + Duration::from_millis(millis as u64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_subscription_reads_with_its_offers() {
        let json = r#"[{"id":"pro.monthly","kind":"subscription","title":"Pro","description":"All of it",
            "price":{"display":"$4.99","micros":4990000,"currency":"USD"},
            "subscription":{"group":"21482","period":{"unit":"month","count":1},
              "offers":[{"id":null,"base_plan":"monthly","phases":[
                {"price":{"display":"Free","micros":0,"currency":"USD"},"period":{"unit":"week","count":1},"cycles":1},
                {"price":{"display":"$4.99","micros":4990000,"currency":"USD"},"period":{"unit":"month","count":1},"cycles":0}]}]}}]"#;
        let products = answer(OK, json, products).unwrap();
        let pro = &products[0];
        assert_eq!(pro.kind, Kind::Subscription);
        assert_eq!(pro.price.micros, 4_990_000);
        let subscription = pro.subscription.as_ref().unwrap();
        assert_eq!(subscription.group.as_deref(), Some("21482"));
        assert_eq!(subscription.period, Period::new(1, Unit::Month));
        let phases = &subscription.offers[0].phases;
        assert_eq!(phases[0].price.micros, 0);
        assert_eq!(phases[0].cycles, 1);
        assert_eq!(phases[1].cycles, 0);
    }

    #[test]
    fn a_transaction_reads_with_its_store_s_proof() {
        let json = r#"{"transaction":{"id":"GPA.1234","original_id":null,"product":"coins","quantity":3,
            "purchased_at":1765000000000,"expires_at":null,"revoked_at":null,"pending":false,
            "finished":false,"auto_renewing":false,"account":"a1","store":"google_play",
            "token":"tok","json":"{}","signature":"sig"}}"#;
        let Outcome::Purchased(transaction) = answer(OK, json, outcome).unwrap() else {
            panic!("a purchase");
        };
        assert_eq!(transaction.quantity, 3);
        assert_eq!(
            transaction.purchased_at,
            UNIX_EPOCH + Duration::from_millis(1_765_000_000_000)
        );
        assert_eq!(transaction.account.as_deref(), Some("a1"));
        assert_eq!(
            transaction.proof,
            Proof::GooglePlay {
                token: "tok".into(),
                json: "{}".into(),
                signature: "sig".into()
            }
        );
        assert_eq!(
            answer(OK, r#"{"pending":true}"#, outcome),
            Ok(Outcome::Pending)
        );
    }

    #[test]
    fn an_error_answers_as_the_service_s() {
        assert_eq!(
            answer(CANCELLED, "", products),
            Err(ServiceError::Cancelled)
        );
        assert_eq!(
            answer(3, "no network", products),
            Err(ServiceError::Failed("no network".into()))
        );
        assert!(matches!(
            answer(OK, "{\"not\":\"a list\"}", products),
            Err(ServiceError::Failed(_))
        ));
    }
}
