//! Lists the products named on the command line and what the user owns,
//! from the store the app runs under.
//!
//! ```text
//! cargo run -p viso-iap --example catalog -- coins.100 pro.monthly
//! ```

use std::future::Future;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use viso_iap::{Reply, Store};

fn main() {
    let ids: Vec<String> = std::env::args().skip(1).collect();
    let store = Store::new();
    match wait(store.products(&ids)) {
        Ok(products) if products.is_empty() => println!("the store sells none of {ids:?}"),
        Ok(products) => {
            for product in products {
                println!(
                    "{} ({:?}): {}",
                    product.id, product.kind, product.price.display
                );
            }
        }
        Err(error) => println!("products: {error}"),
    }
    match wait(store.entitlements()) {
        Ok(owned) => println!("the user owns {} purchases", owned.len()),
        Err(error) => println!("entitlements: {error}"),
    }
}

/// The answer of `reply`, polled until it comes; at most half a minute.
fn wait<T>(mut reply: Reply<T>) -> viso_iap::ServiceResult<T> {
    let mut cx = Context::from_waker(Waker::noop());
    for _ in 0..3000 {
        if let Poll::Ready(answer) = std::pin::Pin::new(&mut reply).poll(&mut cx) {
            return answer;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(viso_iap::ServiceError::TimedOut)
}
