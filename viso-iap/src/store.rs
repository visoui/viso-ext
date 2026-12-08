//! The handle an app sells through.

use std::fmt;

use viso_common::{Reply, ServiceError};

use crate::feed::{SYSTEM, Transactions};
use crate::mock::Mock;
use crate::{Options, Outcome, Product, Status, Transaction, os};

/// The store the app was installed from: the App Store, Google Play.
///
/// Make one as the app starts and ask for its [`transactions`](Self::transactions)
/// then, so a purchase that completed while the app was closed (a renewal,
/// a parent's approval, a purchase on another device) is handed over. Its
/// replies may be awaited anywhere, or taken without an executor through
/// [`Reply::try_take`].
pub struct Store {
    backend: Backend,
}

enum Backend {
    System(os::System),
    Mock(Mock),
}

impl Store {
    /// The platform's store.
    pub fn new() -> Self {
        Self {
            backend: Backend::System(os::System::new()),
        }
    }

    /// A store that answers from a [`Mock`] and records what it was asked,
    /// for tests.
    pub fn mock(mock: &Mock) -> Self {
        Self {
            backend: Backend::Mock(mock.clone()),
        }
    }

    /// The products of `ids` the store sells this user, in the order
    /// asked; an id the store does not know is left out. Fails with
    /// [`ServiceError::Unsupported`] where there is no store for the app.
    pub fn products<S: AsRef<str>>(&self, ids: &[S]) -> Reply<Vec<Product>> {
        let ids: Vec<String> = ids.iter().map(|id| id.as_ref().to_owned()).collect();
        match &self.backend {
            Backend::System(system) => system.products(ids),
            Backend::Mock(mock) => mock.products(ids),
        }
    }

    /// Buy `product`, the store showing its sheet over the app.
    ///
    /// Answers the transaction once paid, or [`Outcome::Pending`] while it
    /// awaits approval or payment; fails with [`ServiceError::Cancelled`]
    /// when the user backs out, and [`ServiceError::Denied`] when the
    /// device may not buy (parental controls, a store turned off).
    pub fn purchase(&self, product: &str, options: &Options) -> Reply<Outcome> {
        match &self.backend {
            Backend::System(system) => system.purchase(product.to_owned(), options.clone()),
            Backend::Mock(mock) => mock.purchase(product, options),
        }
    }

    /// Tell the store the app has granted what `transaction` paid for and
    /// keeps it: a non-consumable, a subscription. Google Play
    /// acknowledges it, the App Store finishes it. Finishing one finished
    /// already does nothing.
    pub fn finish(&self, transaction: &Transaction) -> Reply<()> {
        self.close(transaction, false)
    }

    /// Tell the store the app has granted what `transaction` paid for and
    /// it is used up, so the user can buy the product again: a consumable.
    /// Google Play consumes it; the App Store finishes it, which consumes a
    /// consumable.
    pub fn consume(&self, transaction: &Transaction) -> Reply<()> {
        self.close(transaction, true)
    }

    fn close(&self, transaction: &Transaction, consume: bool) -> Reply<()> {
        if transaction.pending {
            return Reply::err(ServiceError::Failed(
                "a pending transaction is finished once it completes".into(),
            ));
        }
        match &self.backend {
            Backend::System(system) => system.finish(transaction, consume),
            Backend::Mock(mock) => mock.finish(transaction, consume),
        }
    }

    /// The transactions the store hands the app outside a purchase it
    /// awaits: those not finished yet as it starts, renewals, refunds, a
    /// pending purchase completing, a purchase on another device. Grant
    /// and finish each as a purchase's.
    pub fn transactions(&self) -> Transactions {
        match &self.backend {
            Backend::System(system) => {
                let transactions = SYSTEM.stream();
                system.listen();
                transactions
            }
            Backend::Mock(mock) => mock.transactions(),
        }
    }

    /// What the user owns now: non-consumables, subscriptions in force
    /// and, on Google Play, purchases not yet consumed. Read from the
    /// store's copy on the device, without asking the user anything.
    pub fn entitlements(&self) -> Reply<Vec<Transaction>> {
        match &self.backend {
            Backend::System(system) => system.entitlements(),
            Backend::Mock(mock) => mock.entitlements(false),
        }
    }

    /// What the user owns, after bringing the device's copy up to date
    /// with the store: for a "Restore purchases" button. The App Store may
    /// ask the user to sign in; Google Play keeps the copy up to date
    /// itself.
    pub fn restore(&self) -> Reply<Vec<Transaction>> {
        match &self.backend {
            Backend::System(system) => system.restore(),
            Backend::Mock(mock) => mock.entitlements(true),
        }
    }

    /// Where each subscription of `products` the user holds, or held,
    /// stands. The App Store tells every state (a grace period, billing
    /// retry, expiry, revocation) of each subscription group the products
    /// are in; Google Play tells only the subscriptions in force, grace
    /// periods included, and the app's server learns the rest from the
    /// Play Developer API.
    pub fn subscriptions<S: AsRef<str>>(&self, products: &[S]) -> Reply<Vec<Status>> {
        let ids: Vec<String> = products.iter().map(|id| id.as_ref().to_owned()).collect();
        match &self.backend {
            Backend::System(system) => system.subscriptions(ids),
            Backend::Mock(mock) => mock.subscriptions(ids),
        }
    }
}

impl Default for Store {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Store {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let backend = match self.backend {
            Backend::System(_) => "system",
            Backend::Mock(_) => "mock",
        };
        f.debug_struct("Store").field("backend", &backend).finish()
    }
}
