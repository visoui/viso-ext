//! A scripted stand-in for the store, for headless tests.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use viso_common::{Reply, ServiceError, ServiceResult};

use crate::feed::{Feed, Transactions};
use crate::{Options, Outcome, Product, Status, Transaction};

/// One call a [`Mock`] received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Call {
    Products(Vec<String>),
    Purchase(String, Options),
    Finish(String),
    Consume(String),
    Transactions,
    Entitlements,
    Restore,
    Subscriptions(Vec<String>),
}

#[derive(Default)]
struct State {
    calls: Vec<Call>,
    catalog: Vec<Product>,
    purchases: VecDeque<ServiceResult<Outcome>>,
    owned: Vec<Transaction>,
    statuses: Vec<Status>,
    bought: u64,
}

/// Records every call and answers as a store whose catalog is what the
/// test [sells](Self::sell): a purchase of a product in it succeeds (a
/// transaction `mock-1`, `mock-2`, …, which the user then owns) unless the
/// script says otherwise ([`answer_next_purchase`](Self::answer_next_purchase));
/// one of a product outside it fails. Finishing marks an owned transaction
/// finished, consuming takes it away. [`deliver`](Self::deliver) hands a
/// transaction to the app's streams, as a renewal would come.
///
/// Clones share one state: a test keeps a clone to see what the code under
/// test did with the [`Store`](crate::Store) it was given.
#[derive(Clone, Default)]
pub struct Mock {
    state: Rc<RefCell<State>>,
    feed: Arc<Feed>,
}

impl Mock {
    pub fn new() -> Self {
        Self::default()
    }

    /// The calls received so far, oldest first.
    pub fn calls(&self) -> Vec<Call> {
        self.state.borrow().calls.clone()
    }

    /// Put `product` in the catalog.
    pub fn sell(&self, product: Product) {
        self.state.borrow_mut().catalog.push(product);
    }

    /// Answer the next purchase with `answer`.
    pub fn answer_next_purchase(&self, answer: ServiceResult<Outcome>) {
        self.state.borrow_mut().purchases.push_back(answer);
    }

    /// Have the user own `transaction`, as one bought before.
    pub fn own(&self, transaction: Transaction) {
        self.state.borrow_mut().owned.push(transaction);
    }

    /// What the user owns now, finished or not.
    pub fn owned(&self) -> Vec<Transaction> {
        self.state.borrow().owned.clone()
    }

    /// Answer `status` for its subscription.
    pub fn set_status(&self, status: Status) {
        let mut state = self.state.borrow_mut();
        state.statuses.retain(|s| s.product != status.product);
        state.statuses.push(status);
    }

    /// Hand `transaction` to the app, as the store would a renewal or a
    /// pending purchase completing.
    pub fn deliver(&self, transaction: Transaction) {
        self.feed.deliver(transaction);
    }

    pub(crate) fn products(&self, ids: Vec<String>) -> Reply<Vec<Product>> {
        let mut state = self.state.borrow_mut();
        let found = ids
            .iter()
            .filter_map(|id| state.catalog.iter().find(|p| p.id == *id).cloned())
            .collect();
        state.calls.push(Call::Products(ids));
        Reply::ready(Ok(found))
    }

    pub(crate) fn purchase(&self, product: &str, options: &Options) -> Reply<Outcome> {
        let mut state = self.state.borrow_mut();
        state
            .calls
            .push(Call::Purchase(product.to_owned(), options.clone()));
        let answer = match state.purchases.pop_front() {
            Some(answer) => answer,
            None if state.catalog.iter().any(|p| p.id == product) => {
                state.bought += 1;
                let mut transaction = Transaction::new(format!("mock-{}", state.bought), product);
                transaction.account = options.account.clone();
                Ok(Outcome::Purchased(transaction))
            }
            None => Err(ServiceError::Failed(format!(
                "the store sells no `{product}`"
            ))),
        };
        if let Ok(Outcome::Purchased(transaction)) = &answer {
            state.owned.push(transaction.clone());
        }
        Reply::ready(answer)
    }

    pub(crate) fn finish(&self, transaction: &Transaction, consume: bool) -> Reply<()> {
        let mut state = self.state.borrow_mut();
        let id = transaction.id.clone();
        if consume {
            state.owned.retain(|t| t.id != id);
            state.calls.push(Call::Consume(id));
        } else {
            for owned in state.owned.iter_mut().filter(|t| t.id == id) {
                owned.finished = true;
            }
            state.calls.push(Call::Finish(id));
        }
        Reply::ready(Ok(()))
    }

    pub(crate) fn transactions(&self) -> Transactions {
        self.state.borrow_mut().calls.push(Call::Transactions);
        self.feed.stream()
    }

    pub(crate) fn entitlements(&self, restore: bool) -> Reply<Vec<Transaction>> {
        let mut state = self.state.borrow_mut();
        state.calls.push(if restore {
            Call::Restore
        } else {
            Call::Entitlements
        });
        let owned = state.owned.iter().filter(|t| !t.pending).cloned().collect();
        Reply::ready(Ok(owned))
    }

    pub(crate) fn subscriptions(&self, ids: Vec<String>) -> Reply<Vec<Status>> {
        let mut state = self.state.borrow_mut();
        let statuses = state
            .statuses
            .iter()
            .filter(|s| ids.contains(&s.product))
            .cloned()
            .collect();
        state.calls.push(Call::Subscriptions(ids));
        Reply::ready(Ok(statuses))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Kind, Price, State as SubscriptionState, Store};

    fn coins() -> Product {
        Product::new(
            "coins",
            Kind::Consumable,
            Price::new("$0.99", 990_000, "USD"),
        )
    }

    #[test]
    fn the_mock_sells_its_catalog() {
        let mock = Mock::new();
        mock.sell(coins());
        let store = Store::mock(&mock);
        let products = store.products(&["coins", "gone"]).try_take();
        assert_eq!(products, Some(Ok(vec![coins()])));
        let options = Options::new().account("6f1c7f0e-3d1a-4c55-9a43-0b8f6c1b2a11");
        let Some(Ok(Outcome::Purchased(transaction))) =
            store.purchase("coins", &options).try_take()
        else {
            panic!("a purchase of what the catalog holds succeeds");
        };
        assert_eq!(transaction.id, "mock-1");
        assert_eq!(transaction.account, options.account);
        assert!(matches!(
            store.purchase("gone", &Options::new()).try_take(),
            Some(Err(ServiceError::Failed(_)))
        ));
        assert_eq!(
            store.entitlements().try_take(),
            Some(Ok(vec![transaction.clone()]))
        );
        assert_eq!(store.consume(&transaction).try_take(), Some(Ok(())));
        assert_eq!(store.restore().try_take(), Some(Ok(Vec::new())));
        assert_eq!(
            mock.calls(),
            [
                Call::Products(vec!["coins".into(), "gone".into()]),
                Call::Purchase("coins".into(), options),
                Call::Purchase("gone".into(), Options::new()),
                Call::Entitlements,
                Call::Consume("mock-1".into()),
                Call::Restore,
            ]
        );
    }

    #[test]
    fn a_scripted_purchase_and_a_pending_one() {
        let mock = Mock::new();
        mock.sell(coins());
        mock.answer_next_purchase(Err(ServiceError::Cancelled));
        mock.answer_next_purchase(Ok(Outcome::Pending));
        let store = Store::mock(&mock);
        assert_eq!(
            store.purchase("coins", &Options::new()).try_take(),
            Some(Err(ServiceError::Cancelled))
        );
        assert_eq!(
            store.purchase("coins", &Options::new()).try_take(),
            Some(Ok(Outcome::Pending))
        );
        // It completes later, on the stream.
        let mut transactions = store.transactions();
        mock.deliver(Transaction::new("later", "coins"));
        assert_eq!(transactions.try_next().map(|t| t.id), Some("later".into()));
        let mut pending = Transaction::new("p", "coins");
        pending.pending = true;
        assert!(matches!(
            store.finish(&pending).try_take(),
            Some(Err(ServiceError::Failed(_)))
        ));
    }

    #[test]
    fn a_status_answers_for_its_subscription() {
        let mock = Mock::new();
        let status = Status {
            product: "pro".into(),
            state: SubscriptionState::GracePeriod,
            will_renew: true,
            expires_at: None,
            transaction: None,
        };
        mock.set_status(status.clone());
        let store = Store::mock(&mock);
        assert_eq!(
            store.subscriptions(&["pro", "other"]).try_take(),
            Some(Ok(vec![status]))
        );
        assert!(SubscriptionState::GracePeriod.is_entitled());
        assert!(!SubscriptionState::BillingRetry.is_entitled());
    }
}
