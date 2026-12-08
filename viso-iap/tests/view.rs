//! A `.vs` view lists, buys and finishes through `viso::iap`, and reads
//! each transaction the store hands over, with no Rust of the app's own.

#![cfg(feature = "dsl")]

use std::time::Duration;

use viso::__test_support::drive_accessible;
use viso::prelude::*;
use viso_iap::{Call, Kind, Mock, Period, Price, Product, Store, Transaction, Unit};

const STEP: Duration = Duration::from_millis(16);

struct App;

impl Application for App {
    fn new(_cx: &mut AppCx) -> Self {
        App
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/shop.vs")(cx);
    }
}

#[test]
fn a_view_buys_finishes_and_hears_a_renewal() {
    let mock = Mock::new();
    mock.sell(Product::new(
        "coins",
        Kind::Consumable,
        Price::new("$0.99", 990_000, "USD"),
    ));
    mock.sell(
        Product::new(
            "pro",
            Kind::Subscription,
            Price::new("$4.99", 4_990_000, "USD"),
        )
        .renewing(Period::new(1, Unit::Month)),
    );
    viso_iap::dsl::use_store(Store::mock(&mock));
    let mut app = drive_accessible::<App>(STEP);
    app.step([], 8);
    assert!(app.says("2 listed"), "{:?}", app.published());
    assert!(app.says("bought pro as mock-1"), "{:?}", app.published());
    assert!(
        app.says("owns pro true coins false"),
        "{:?}",
        app.published()
    );
    assert!(mock.calls().contains(&Call::Finish("mock-1".into())));
    assert!(mock.owned()[0].finished);
    mock.deliver(Transaction::new("renewal", "pro"));
    app.step([], 4);
    assert!(app.says("#1 pro app_store"), "{:?}", app.published());
}

struct Documented;

impl Application for Documented {
    fn new(_cx: &mut AppCx) -> Self {
        Documented
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/documented.vs")(cx);
    }
}

#[test]
fn the_documented_shop_lists_and_buys() {
    let mock = Mock::new();
    mock.sell(
        Product::new(
            "coins.100",
            Kind::Consumable,
            Price::new("$0.99", 990_000, "USD"),
        )
        .title("100 coins"),
    );
    viso_iap::dsl::use_store(Store::mock(&mock));
    let mut app = drive_accessible::<Documented>(STEP);
    app.step([], 6);
    assert!(app.says("100 coins $0.99"), "{:?}", app.published());
}
