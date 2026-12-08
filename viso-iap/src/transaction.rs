//! What a purchase leaves: transactions, the proof the app's server
//! checks, and the state of a subscription.

use std::time::SystemTime;

/// A purchase the user made: answered by [`purchase`](crate::Store::purchase),
/// on the [transaction stream](crate::Store::transactions), and among what
/// the user [owns](crate::Store::entitlements).
///
/// Before giving the user what they paid for, the app's server checks the
/// [`proof`](Self::proof) with the store; the app then
/// [finishes](crate::Store::finish) or [consumes](crate::Store::consume)
/// the transaction. Google Play refunds a purchase left unfinished three
/// days; the App Store hands an unfinished one to the app again at each
/// launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transaction {
    /// Its identifier: the App Store's transaction id, Google Play's order
    /// id (its purchase token while it is pending).
    pub id: String,
    /// The transaction that began what this one renews or restores (App
    /// Store).
    pub original_id: Option<String>,
    /// The product bought.
    pub product: String,
    pub quantity: u32,
    pub purchased_at: SystemTime,
    /// When a subscription it pays for ends, if the store says.
    pub expires_at: Option<SystemTime>,
    /// When the store refunded or revoked it (App Store).
    pub revoked_at: Option<SystemTime>,
    /// Whether it awaits payment or approval: nothing is owed the user
    /// yet. It comes again on the stream once it completes.
    pub pending: bool,
    /// Whether the app already finished or consumed it.
    pub finished: bool,
    /// Whether the subscription it pays for renews (Google Play).
    pub auto_renewing: Option<bool>,
    /// The account the app tied it to with
    /// [`Options::account`](crate::Options::account).
    pub account: Option<String>,
    /// What the app's server checks with the store.
    pub proof: Proof,
}

impl Transaction {
    /// A transaction `id` of `product`, completed now, its proof a JWS of
    /// `"mock"`: for a [`Mock`](crate::Mock).
    pub fn new(id: impl Into<String>, product: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            original_id: None,
            product: product.into(),
            quantity: 1,
            purchased_at: SystemTime::now(),
            expires_at: None,
            revoked_at: None,
            pending: false,
            finished: false,
            auto_renewing: None,
            account: None,
            proof: Proof::AppStore {
                jws: "mock".into(),
                verified: true,
            },
        }
    }
}

/// What proves a purchase to the app's server, which checks it with the
/// store before it grants anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Proof {
    /// The transaction as the App Store signed it, a JWS: the server
    /// verifies its signature chain up to Apple's root certificate, or
    /// looks the transaction up with the App Store Server API.
    AppStore {
        jws: String,
        /// Whether StoreKit verified the signature on the device. A server
        /// verifies it again; a transaction that fails it is not to be
        /// trusted.
        verified: bool,
    },
    /// Google Play's purchase token, which the server looks up with the
    /// Play Developer API; with the purchase as JSON and its signature by
    /// the app's licensing key.
    GooglePlay {
        token: String,
        json: String,
        signature: String,
    },
}

/// How a purchase ended, short of an error.
// One answer of one purchase, matched on at once: a box would only make
// the match longer.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Paid: have the server check it, grant it, then finish it.
    Purchased(Transaction),
    /// Waiting for a parent's approval (Ask to Buy) or a payment that
    /// takes time; its transaction comes on the stream once it completes.
    Pending,
}

/// Where a subscription the user holds, or held, stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// The subscription.
    pub product: String,
    pub state: State,
    /// Whether it renews at the end of the period.
    pub will_renew: bool,
    /// When the current period ends.
    pub expires_at: Option<SystemTime>,
    /// The transaction that pays for the period.
    pub transaction: Option<Transaction>,
}

/// The state of a subscription.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    /// Paid for the current period.
    Active,
    /// A renewal failed to charge, but the user keeps it while the store
    /// retries.
    GracePeriod,
    /// A renewal failed to charge and the user no longer has it while the
    /// store retries (App Store).
    BillingRetry,
    /// Over.
    Expired,
    /// Refunded or revoked (App Store).
    Revoked,
}

impl State {
    /// Its name, as `.vs` reads it.
    pub fn as_str(self) -> &'static str {
        match self {
            State::Active => "active",
            State::GracePeriod => "grace_period",
            State::BillingRetry => "billing_retry",
            State::Expired => "expired",
            State::Revoked => "revoked",
        }
    }

    /// Whether the user has what the subscription gives.
    pub fn is_entitled(self) -> bool {
        matches!(self, State::Active | State::GracePeriod)
    }
}

/// What a purchase is asked with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    /// The user's account in the app, which the transaction carries back
    /// ([`Transaction::account`]) so the server ties it to them: a UUID,
    /// as the App Store takes it.
    pub account: Option<String>,
    /// Which of a Google Play subscription's offers ([`Offer`](crate::Offer))
    /// to take: its offer id, or its base plan's id; the base plan when
    /// `None`. The App Store gives a user its introductory offer itself.
    pub offer: Option<String>,
}

impl Options {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn account(mut self, account: impl Into<String>) -> Self {
        self.account = Some(account.into());
        self
    }

    #[must_use]
    pub fn offer(mut self, offer: impl Into<String>) -> Self {
        self.offer = Some(offer.into());
        self
    }
}
