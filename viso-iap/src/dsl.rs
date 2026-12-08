//! `viso::iap` for `.vs` views (the `dsl` feature): list what the app
//! sells, buy it, finish it and restore what the user owns, with no Rust of
//! the app's own.
//!
//! ```vs
//! import viso::iap::{Product, products, purchase, finish}
//!
//! export component Shop {
//!     state items: List<Product> = []
//!     state said = ""
//!
//!     task load() -> Result<List<Product>, String> {
//!         await products(["coins.100", "pro.monthly"])
//!     }
//!
//!     task buy(id: String) -> Result<String, String> {
//!         let bought = await purchase(id, None)
//!         match bought {
//!             Ok(p) => match p.transaction {
//!                 // Have the server check `t.proof` before granting it.
//!                 Some(t) => {
//!                     let finished = await finish(t)
//!                     match finished {
//!                         Ok(_) => Ok("bought {t.product}"),
//!                         Err(why) => Err(why),
//!                     }
//!                 }
//!                 None => Ok("waiting for approval"),
//!             },
//!             Err(why) => Err(why),
//!         }
//!     }
//!
//!     effect begin {
//!         start load() as loading {
//!             success (found) { items = found }
//!             error (why) { said = why }
//!         }
//!     }
//!
//!     view {
//!         Column {
//!             for item in items key item.id {
//!                 Button("{item.title} {item.price}") {
//!                     on click {
//!                         start buy(item.id) as buying {
//!                             success (s) { said = s }
//!                             error (why) { said = why }
//!                         }
//!                     }
//!                 }
//!             }
//!             Text(said)
//!         }
//!     }
//! }
//! ```
//!
//! The library holds one [`Store`] for the process, made on first use, and
//! one stream of its [transactions](Store::transactions), numbered from 1
//! as they come; the newest 64 are kept, so each view reads every one from
//! where it last saw. A transaction a view finishes or consumes is the
//! crate's own, kept by its id. [`use_store`] puts another store in its
//! place, a [`Store::mock`] in a test.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{SystemTime, UNIX_EPOCH};

use viso::native::{NativeData, NativeLibrary, native};

use crate::{
    Options, Outcome, Product as StoreProduct, Proof, Status as StoreStatus, Store,
    Transaction as StoreTransaction, Transactions,
};

/// The library `.vs` imports as `viso::iap`.
pub static NATIVES: &[&NativeLibrary] = &[&IAP];

static IAP: NativeLibrary = NativeLibrary {
    path: "viso::iap",
    version: 1,
    functions: &[
        // The products of `ids` the store sells this user, in that order.
        native!(task "products" async |_cx, ids: Vec<String>| -> Result<Vec<Product>, String> {
            let reply = with(|shop| shop.store.products(&ids));
            Ok(async move {
                Ok(reply
                    .await
                    .map(|products| products.iter().map(Product::from).collect())
                    .map_err(|e| e.to_string()))
            })
        }),
        // Buy `product`, tied to the user's `account` (a UUID) when given;
        // `cancelled` when the user backs out.
        native!(task "purchase" async |_cx, product: String, account: Option<String>| -> Result<Purchase, String> {
            let options = Options {
                account,
                offer: None,
            };
            let reply = with(|shop| shop.store.purchase(&product, &options));
            Ok(async move {
                Ok(match reply.await {
                    Ok(Outcome::Purchased(transaction)) => Ok(Purchase {
                        pending: false,
                        transaction: Some(with(|shop| shop.keep(transaction, 0))),
                    }),
                    Ok(Outcome::Pending) => Ok(Purchase {
                        pending: true,
                        transaction: None,
                    }),
                    Err(error) => Err(error.to_string()),
                })
            })
        }),
        // Tell the store the app granted and keeps what `transaction` paid
        // for.
        native!(task "finish" async |_cx, transaction: Transaction| -> Result<(), String> {
            let reply = with(|shop| {
                let transaction = shop.find(&transaction);
                shop.store.finish(&transaction)
            });
            Ok(async move { Ok(reply.await.map_err(|e| e.to_string())) })
        }),
        // Tell the store the app granted what `transaction` paid for and it
        // is used up, so the user can buy it again.
        native!(task "consume" async |_cx, transaction: Transaction| -> Result<(), String> {
            let reply = with(|shop| {
                let transaction = shop.find(&transaction);
                shop.store.consume(&transaction)
            });
            Ok(async move { Ok(reply.await.map_err(|e| e.to_string())) })
        }),
        // What the user owns now.
        native!(task "entitlements" async |_cx| -> Result<Vec<Transaction>, String> {
            let reply = with(|shop| shop.store.entitlements());
            Ok(async move { Ok(owned(reply.await)) })
        }),
        // What the user owns, the device's copy brought up to date first:
        // for a "Restore purchases" button.
        native!(task "restore" async |_cx| -> Result<Vec<Transaction>, String> {
            let reply = with(|shop| shop.store.restore());
            Ok(async move { Ok(owned(reply.await)) })
        }),
        // Where each subscription of `ids` the user holds, or held, stands.
        native!(task "subscriptions" async |_cx, ids: Vec<String>| -> Result<Vec<Status>, String> {
            let reply = with(|shop| shop.store.subscriptions(&ids));
            Ok(async move {
                Ok(reply
                    .await
                    .map(|statuses| statuses.iter().map(Status::from).collect())
                    .map_err(|e| e.to_string()))
            })
        }),
        // The first transaction numbered past `seen` the store hands the
        // app outside a purchase (renewals, approvals, purchases made
        // elsewhere), once there is one.
        native!(task "next_transaction" async |_cx, seen: i64| -> Transaction {
            Ok(poll_fn(move |cx| with(|shop| shop.poll_after(seen, cx)).map(Ok)))
        }),
        // Whether `owned` holds a transaction of `product`.
        native!(fn "owns" |_cx, owned: Vec<Transaction>, product: String| -> bool {
            Ok(owned.iter().any(|t| t.product == product && !t.pending))
        })
        .pure(),
    ],
    types: &[
        Product::TYPE,
        Period::TYPE,
        Purchase::TYPE,
        Transaction::TYPE,
        Status::TYPE,
    ],
    traits: &[],
    derives: &[],
    widgets: &[],
    session: None,
};

/// A product the store sells ([`crate::Product`]).
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::iap::Product")]
pub struct Product {
    pub id: String,
    /// `consumable`, `non_consumable`, `one_time`, `subscription` or
    /// `non_renewing` ([`crate::Kind`]).
    pub kind: String,
    pub title: String,
    pub description: String,
    /// Its price as the store shows it: `$4.99`.
    pub price: String,
    /// Its price in millionths of the currency's unit.
    pub price_micros: i64,
    /// The price's ISO 4217 currency.
    pub currency: String,
    /// How often it renews, when it is a subscription.
    pub period: Option<Period>,
}

/// How often a subscription renews ([`crate::Period`]).
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::iap::Period")]
pub struct Period {
    /// `day`, `week`, `month` or `year`.
    pub unit: String,
    pub count: i64,
}

/// How a purchase ended ([`Outcome`]).
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::iap::Purchase")]
pub struct Purchase {
    /// Waiting for approval or payment; the transaction comes from
    /// `next_transaction` once it completes.
    pub pending: bool,
    /// The transaction, once paid.
    pub transaction: Option<Transaction>,
}

/// A purchase the user made ([`crate::Transaction`]).
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::iap::Transaction")]
pub struct Transaction {
    /// Its number on the stream `next_transaction` reads, from 1; 0 for
    /// one a purchase or a query answered.
    pub number: i64,
    pub id: String,
    pub product: String,
    pub quantity: i64,
    pub pending: bool,
    pub finished: bool,
    /// Milliseconds since 1970.
    pub purchased_at: i64,
    pub expires_at: Option<i64>,
    /// `app_store` or `google_play`.
    pub store: String,
    /// What the app's server checks with the store: the App Store's signed
    /// transaction (a JWS), Google Play's purchase token.
    pub proof: String,
}

/// Where a subscription stands ([`crate::Status`]).
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::iap::Status")]
pub struct Status {
    pub product: String,
    /// `active`, `grace_period`, `billing_retry`, `expired` or `revoked`.
    pub state: String,
    pub will_renew: bool,
    pub expires_at: Option<i64>,
}

impl From<&StoreProduct> for Product {
    fn from(product: &StoreProduct) -> Self {
        Product {
            id: product.id.clone(),
            kind: product.kind.as_str().to_owned(),
            title: product.title.clone(),
            description: product.description.clone(),
            price: product.price.display.clone(),
            price_micros: product.price.micros,
            currency: product.price.currency.clone(),
            period: product.subscription.as_ref().map(|s| Period {
                unit: s.period.unit.as_str().to_owned(),
                count: i64::from(s.period.count),
            }),
        }
    }
}

impl From<&StoreStatus> for Status {
    fn from(status: &StoreStatus) -> Self {
        Status {
            product: status.product.clone(),
            state: status.state.as_str().to_owned(),
            will_renew: status.will_renew,
            expires_at: status.expires_at.map(millis),
        }
    }
}

fn millis(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn record(transaction: &StoreTransaction, number: i64) -> Transaction {
    let (store, proof) = match &transaction.proof {
        Proof::AppStore { jws, .. } => ("app_store", jws.clone()),
        Proof::GooglePlay { token, .. } => ("google_play", token.clone()),
    };
    Transaction {
        number,
        id: transaction.id.clone(),
        product: transaction.product.clone(),
        quantity: i64::from(transaction.quantity),
        pending: transaction.pending,
        finished: transaction.finished,
        purchased_at: millis(transaction.purchased_at),
        expires_at: transaction.expires_at.map(millis),
        store: store.to_owned(),
        proof,
    }
}

/// What the user owns, as records the library keeps the transactions of.
fn owned(
    answer: viso_common::ServiceResult<Vec<StoreTransaction>>,
) -> Result<Vec<Transaction>, String> {
    answer
        .map(|owned| {
            with(|shop| {
                owned
                    .into_iter()
                    .map(|transaction| shop.keep(transaction, 0))
                    .collect()
            })
        })
        .map_err(|e| e.to_string())
}

/// Have the library buy through `store` from now on, its transactions
/// numbered from 1 again: a [`Store::mock`] in a test.
pub fn use_store(store: Store) {
    SHOP.with(|shop| *shop.borrow_mut() = Some(Shop::new(store)));
}

/// How many streamed transactions are kept for views to read.
const KEPT: usize = 64;

thread_local! {
    /// The library's store and the transactions it has had: views run on
    /// the UI thread.
    static SHOP: RefCell<Option<Shop>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut Shop) -> T) -> T {
    SHOP.with(|shop| {
        f(shop
            .borrow_mut()
            .get_or_insert_with(|| Shop::new(Store::new())))
    })
}

struct Shop {
    store: Store,
    transactions: Transactions,
    /// The newest [`KEPT`] streamed transactions, oldest first.
    streamed: VecDeque<Transaction>,
    /// The number of the last transaction streamed.
    count: i64,
    /// Every transaction handed to a view, by id, to finish.
    known: HashMap<String, StoreTransaction>,
    /// Wakes every view waiting when the stream has a transaction.
    waiting: Arc<Waiting>,
}

impl Shop {
    fn new(store: Store) -> Shop {
        Shop {
            transactions: store.transactions(),
            store,
            streamed: VecDeque::new(),
            count: 0,
            known: HashMap::new(),
            waiting: Arc::default(),
        }
    }

    /// `transaction` as a view's record numbered `number`, kept to finish.
    fn keep(&mut self, transaction: StoreTransaction, number: i64) -> Transaction {
        let shown = record(&transaction, number);
        self.known.insert(transaction.id.clone(), transaction);
        shown
    }

    /// The crate's transaction a view's record stands for.
    fn find(&self, shown: &Transaction) -> StoreTransaction {
        self.known.get(&shown.id).cloned().unwrap_or_else(|| {
            let mut transaction = StoreTransaction::new(shown.id.clone(), shown.product.clone());
            transaction.pending = shown.pending;
            transaction.finished = shown.finished;
            transaction.proof = match shown.store.as_str() {
                "google_play" => Proof::GooglePlay {
                    token: shown.proof.clone(),
                    json: String::new(),
                    signature: String::new(),
                },
                _ => Proof::AppStore {
                    jws: shown.proof.clone(),
                    verified: false,
                },
            };
            transaction
        })
    }

    /// The first streamed transaction numbered past `seen`, taking what
    /// the stream has; else `cx` is woken when it has more.
    fn poll_after(&mut self, seen: i64, cx: &mut Context<'_>) -> Poll<Transaction> {
        loop {
            if let Some(transaction) = self.streamed.iter().find(|t| t.number > seen) {
                return Poll::Ready(transaction.clone());
            }
            self.waiting.add(cx.waker());
            let waker = Waker::from(self.waiting.clone());
            let polled = {
                let next = pin!(self.transactions.next());
                next.poll(&mut Context::from_waker(&waker))
            };
            match polled {
                Poll::Ready(transaction) => {
                    self.count += 1;
                    let shown = self.keep(transaction, self.count);
                    if self.streamed.len() == KEPT {
                        self.streamed.pop_front();
                    }
                    self.streamed.push_back(shown);
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

/// The wakers of the views waiting for a transaction.
#[derive(Default)]
struct Waiting(Mutex<Vec<Waker>>);

impl Waiting {
    fn add(&self, waker: &Waker) {
        let mut wakers = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !wakers.iter().any(|w| w.will_wake(waker)) {
            wakers.push(waker.clone());
        }
    }
}

impl Wake for Waiting {
    fn wake(self: Arc<Self>) {
        let wakers = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        for waker in wakers {
            waker.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, Mock, Price, Unit};

    #[test]
    fn schema() {
        viso::native::check(NATIVES, "natives.json");
    }

    #[test]
    fn a_view_reads_a_product_and_each_streamed_transaction() {
        let pro = StoreProduct::new(
            "pro",
            Kind::Subscription,
            Price::new("$4.99", 4_990_000, "USD"),
        )
        .renewing(crate::Period::new(1, Unit::Month));
        let shown = Product::from(&pro);
        assert_eq!(shown.kind, "subscription");
        assert_eq!(
            shown.period,
            Some(Period {
                unit: "month".into(),
                count: 1
            })
        );
        let mock = Mock::new();
        use_store(Store::mock(&mock));
        let woken = Arc::new(Waiting::default());
        let waker = Waker::from(woken.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(with(|shop| shop.poll_after(0, &mut cx)).is_pending());
        mock.deliver(StoreTransaction::new("renewal", "pro"));
        let Poll::Ready(first) = with(|shop| shop.poll_after(0, &mut cx)) else {
            panic!("the renewal is there");
        };
        assert_eq!((first.number, first.id.as_str()), (1, "renewal"));
        assert_eq!(first.store, "app_store");
        // Finishing it finds the crate's own.
        assert_eq!(with(|shop| shop.find(&first)).id, "renewal");
    }
}
