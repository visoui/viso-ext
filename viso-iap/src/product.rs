//! What the store sells: products, their prices and, for a subscription,
//! its period and offers.

/// A product the app sells, as the store describes it to this user: in
/// their language, priced in their currency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Product {
    /// Its identifier in App Store Connect or the Play Console.
    pub id: String,
    pub kind: Kind,
    /// Its name.
    pub title: String,
    pub description: String,
    /// What it costs; for a subscription, each period after its offers.
    pub price: Price,
    /// Its period and offers, when it is a subscription.
    pub subscription: Option<Subscription>,
}

impl Product {
    /// A product `id` of `kind` at `price`, with `id` as its title: for a
    /// [`Mock`](crate::Mock)'s catalog.
    pub fn new(id: impl Into<String>, kind: Kind, price: Price) -> Self {
        let id = id.into();
        Self {
            title: id.clone(),
            id,
            kind,
            description: String::new(),
            price,
            subscription: None,
        }
    }

    /// It titled `title`.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// It renewing every `period`, with no offers.
    #[must_use]
    pub fn renewing(mut self, period: Period) -> Self {
        self.subscription = Some(Subscription {
            group: None,
            period,
            offers: Vec::new(),
        });
        self
    }
}

/// What a product is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Bought, used up and bought again: coins, lives. Its transaction is
    /// [consumed](crate::Store::consume).
    Consumable,
    /// Bought once and kept: a level pack, the full version.
    NonConsumable,
    /// Bought once, used up or kept as the app decides: Google Play does
    /// not tell the two apart. The app [consumes](crate::Store::consume)
    /// what is used up and [finishes](crate::Store::finish) what is kept.
    OneTime,
    /// Renews each period until the user cancels it.
    Subscription,
    /// Lasts a time and does not renew (App Store): the app tracks when
    /// it ends.
    NonRenewing,
}

impl Kind {
    /// Its name, as `.vs` reads it.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Consumable => "consumable",
            Kind::NonConsumable => "non_consumable",
            Kind::OneTime => "one_time",
            Kind::Subscription => "subscription",
            Kind::NonRenewing => "non_renewing",
        }
    }
}

/// An amount the store charges.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Price {
    /// As the store shows it, in the user's currency and locale: `$4.99`,
    /// `4,99 €`, `Free`.
    pub display: String,
    /// The amount in millionths of the currency's unit: `4_990_000` for
    /// 4.99.
    pub micros: i64,
    /// Its ISO 4217 code: `USD`.
    pub currency: String,
}

impl Price {
    /// `micros` millionths of `currency`, shown as `display`.
    pub fn new(display: impl Into<String>, micros: i64, currency: impl Into<String>) -> Self {
        Self {
            display: display.into(),
            micros,
            currency: currency.into(),
        }
    }
}

/// A subscription's terms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    /// The App Store subscription group it is in: the user holds one
    /// subscription of a group at a time.
    pub group: Option<String>,
    /// How often it renews.
    pub period: Period,
    /// The offers this user can take, in the store's order: a free trial
    /// or an introductory price (App Store, when the user may still take
    /// it), each base plan and offer (Google Play).
    pub offers: Vec<Offer>,
}

/// A way to take a subscription: what is charged, phase by phase.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// The offer's identifier: Google Play's offer id, the App Store's
    /// promotional offer id; `None` for a base plan or the introductory
    /// offer.
    pub id: Option<String>,
    /// The Google Play base plan it is of.
    pub base_plan: Option<String>,
    /// What is charged, in order; the last recurs while the subscription
    /// does.
    pub phases: Vec<Phase>,
}

/// A stretch of a subscription at one price.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phase {
    /// What each period of it costs; zero for a free trial.
    pub price: Price,
    pub period: Period,
    /// How many periods it lasts; 0 while the subscription renews.
    pub cycles: u32,
}

/// A length of time a store bills by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Period {
    pub unit: Unit,
    pub count: u32,
}

impl Period {
    pub fn new(count: u32, unit: Unit) -> Self {
        Self { unit, count }
    }
}

/// The unit of a [`Period`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unit {
    Day,
    Week,
    Month,
    Year,
}

impl Unit {
    /// Its name, as `.vs` reads it.
    pub fn as_str(self) -> &'static str {
        match self {
            Unit::Day => "day",
            Unit::Week => "week",
            Unit::Month => "month",
            Unit::Year => "year",
        }
    }
}
