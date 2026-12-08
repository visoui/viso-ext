//! Apple platforms: StoreKit 2, through the Swift the crate's build script
//! compiles (`apple/Store.swift`); it answers each request through
//! `viso_iap_answer` and hands transactions over through `viso_iap_update`.

use std::ffi::{CStr, CString, c_char};
use std::ptr;

use viso_common::{Reply, ServiceError};

use super::requests::{self, done, request};
use crate::feed::SYSTEM;
use crate::{Options, Outcome, Product, Status, Transaction, wire};

unsafe extern "C" {
    fn viso_iap_products(request: u64, ids: *const c_char);
    fn viso_iap_purchase(request: u64, product: *const c_char, account: *const c_char);
    fn viso_iap_finish(request: u64, transaction: *const c_char);
    fn viso_iap_listen();
    fn viso_iap_entitlements(request: u64);
    fn viso_iap_restore(request: u64);
    fn viso_iap_subscriptions(request: u64, ids: *const c_char);
}

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn products(&self, ids: Vec<String>) -> Reply<Vec<Product>> {
        let (id, reply) = request(wire::products);
        match list(&ids) {
            // SAFETY: the Swift half copies the string before returning.
            Ok(ids) => unsafe { viso_iap_products(id, ids.as_ptr()) },
            Err(error) => requests::fail(id, &error),
        }
        reply
    }

    pub(crate) fn purchase(&self, product: String, options: Options) -> Reply<Outcome> {
        let (id, reply) = request(wire::outcome);
        let strings = c_string(&product).and_then(|product| {
            let account = options.account.as_deref().map(c_string).transpose()?;
            Ok((product, account))
        });
        match strings {
            // SAFETY: the Swift half copies both strings (the account may
            // be null) before returning.
            Ok((product, account)) => unsafe {
                viso_iap_purchase(
                    id,
                    product.as_ptr(),
                    account.as_ref().map_or(ptr::null(), |a| a.as_ptr()),
                );
            },
            Err(error) => requests::fail(id, &error),
        }
        reply
    }

    pub(crate) fn finish(&self, transaction: &Transaction, _consume: bool) -> Reply<()> {
        if transaction.finished {
            return Reply::ready(Ok(()));
        }
        let (id, reply) = done();
        match c_string(&transaction.id) {
            // SAFETY: the Swift half copies the string before returning.
            Ok(transaction) => unsafe { viso_iap_finish(id, transaction.as_ptr()) },
            Err(error) => requests::fail(id, &error),
        }
        reply
    }

    pub(crate) fn listen(&self) {
        // SAFETY: takes nothing; listens once however often it is called.
        unsafe { viso_iap_listen() }
    }

    pub(crate) fn entitlements(&self) -> Reply<Vec<Transaction>> {
        let (id, reply) = request(wire::transactions);
        // SAFETY: takes the request's id alone.
        unsafe { viso_iap_entitlements(id) }
        reply
    }

    pub(crate) fn restore(&self) -> Reply<Vec<Transaction>> {
        let (id, reply) = request(wire::transactions);
        // SAFETY: takes the request's id alone.
        unsafe { viso_iap_restore(id) }
        reply
    }

    pub(crate) fn subscriptions(&self, ids: Vec<String>) -> Reply<Vec<Status>> {
        let (id, reply) = request(wire::statuses);
        match list(&ids) {
            // SAFETY: the Swift half copies the string before returning.
            Ok(ids) => unsafe { viso_iap_subscriptions(id, ids.as_ptr()) },
            Err(error) => requests::fail(id, &error),
        }
        reply
    }
}

/// `ids` as the JSON list the Swift half reads.
fn list(ids: &[String]) -> Result<CString, ServiceError> {
    c_string(&serde_json::Value::from(ids.to_vec()).to_string())
}

fn c_string(text: &str) -> Result<CString, ServiceError> {
    CString::new(text).map_err(|_| ServiceError::Failed(format!("`{text}` holds a NUL")))
}

/// The answer of the Swift half to the request `request`.
///
/// # Safety
///
/// `text` is a NUL-terminated string, live for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn viso_iap_answer(request: u64, kind: i32, text: *const c_char) {
    // SAFETY: the caller's contract.
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    requests::answer(request, kind, &text);
}

/// A transaction the Swift half hands over, as JSON.
///
/// # Safety
///
/// `text` is a NUL-terminated string, live for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn viso_iap_update(text: *const c_char) {
    // SAFETY: the caller's contract.
    let text = unsafe { CStr::from_ptr(text) }.to_string_lossy();
    if let Ok(transaction) = wire::answer(wire::OK, &text, wire::transaction) {
        SYSTEM.deliver(transaction);
    }
}
