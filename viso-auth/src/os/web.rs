//! The web: WebAuthn's platform authenticator, with user verification
//! required.
//!
//! WebAuthn verifies a user only against a credential, so the first
//! authentication creates one for the page on the platform authenticator
//! and keeps its id in `localStorage`; later ones ask for an assertion of
//! it. Both require user verification, and an assertion counts only when
//! the authenticator says it verified the user. Nothing goes to a server:
//! the challenge is random and the signature unchecked, as the check is
//! the device's own.

use std::cell::RefCell;

use js_sys::{Array, Object, Reflect, Uint8Array};
use viso_common::{Reply, ServiceError, ServiceResult, reply};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{AbortController, DomException};

use crate::{Availability, BiometricState, Prompt};

/// Where the credential's id is kept.
const KEY: &str = "viso-auth.credential";
/// How long the browser waits for the user, in milliseconds.
const TIMEOUT: u32 = 120_000;
/// The authenticator data's flag for a verified user.
const USER_VERIFIED: u8 = 0x04;

#[derive(Default)]
pub(crate) struct System {
    /// The prompt showing, to abort it.
    showing: RefCell<Option<AbortController>>,
}

impl System {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn availability(&self) -> Reply<Availability> {
        let Some(class) = credential_class() else {
            return Reply::ready(Ok(Availability::none()));
        };
        let check = Reflect::get(
            &class,
            &"isUserVerifyingPlatformAuthenticatorAvailable".into(),
        )
        .ok()
        .and_then(|f| f.dyn_into::<js_sys::Function>().ok());
        let Some(promise) = check
            .and_then(|f| f.call0(&class).ok())
            .and_then(|p| p.dyn_into::<js_sys::Promise>().ok())
        else {
            return Reply::ready(Ok(Availability::none()));
        };
        let (completer, reply) = reply();
        spawn_local(async move {
            let available = JsFuture::from(promise)
                .await
                .is_ok_and(|answer| answer.is_truthy());
            completer.complete(Ok(if available {
                Availability {
                    biometrics: BiometricState::Ready,
                    kinds: Vec::new(),
                    passcode: true,
                }
            } else {
                Availability::none()
            }));
        });
        reply
    }

    pub(crate) fn authenticate(&self, prompt: &Prompt) -> Reply<()> {
        self.cancel();
        let Some(credentials) = credentials() else {
            return Reply::err(ServiceError::Unsupported);
        };
        let Ok(abort) = AbortController::new() else {
            return Reply::err(ServiceError::Unsupported);
        };
        let request = match stored() {
            Some(id) => assertion(&id, &abort),
            None => creation(&prompt.reason, &abort),
        };
        let promise = request.and_then(|(options, creating)| {
            let method = if creating { "create" } else { "get" };
            let call: js_sys::Function = Reflect::get(&credentials, &method.into())?.dyn_into()?;
            let promise: js_sys::Promise = call.call1(&credentials, &options)?.dyn_into()?;
            Ok((promise, creating))
        });
        let (promise, creating) = match promise {
            Ok(started) => started,
            Err(error) => return Reply::err(failure(error)),
        };
        *self.showing.borrow_mut() = Some(abort);
        let (completer, reply) = reply();
        spawn_local(async move {
            let answer = JsFuture::from(promise).await.map_err(failure);
            completer.complete(answer.and_then(|credential| {
                if creating {
                    keep(&credential)
                } else {
                    verified(&credential)
                }
            }));
        });
        reply
    }

    pub(crate) fn cancel(&self) {
        if let Some(abort) = self.showing.borrow_mut().take() {
            abort.abort();
        }
    }
}

fn credential_class() -> Option<JsValue> {
    Reflect::get(&js_sys::global(), &"PublicKeyCredential".into())
        .ok()
        .filter(|class| !class.is_undefined())
}

fn credentials() -> Option<JsValue> {
    credential_class()?;
    Some(web_sys::window()?.navigator().credentials().into())
}

fn storage() -> Option<web_sys::Storage> {
    web_sys::window()?.local_storage().ok().flatten()
}

/// The credential's id, if one was created.
fn stored() -> Option<Vec<u8>> {
    let text = storage()?.get_item(KEY).ok().flatten()?;
    let bytes: Option<Vec<u8>> = (0..text.len() / 2)
        .map(|i| u8::from_str_radix(text.get(i * 2..i * 2 + 2)?, 16).ok())
        .collect();
    bytes.filter(|bytes| !bytes.is_empty())
}

/// Keep the id of a created credential; creating it verified the user.
fn keep(credential: &JsValue) -> ServiceResult<()> {
    let id = Reflect::get(credential, &"rawId".into()).map_err(failure)?;
    let id = Uint8Array::new(&id).to_vec();
    let text: String = id.iter().map(|b| format!("{b:02x}")).collect();
    if let Some(storage) = storage() {
        // Without storage the next prompt creates another credential.
        let _ = storage.set_item(KEY, &text);
    }
    Ok(())
}

/// Whether the assertion says the authenticator verified the user.
fn verified(credential: &JsValue) -> ServiceResult<()> {
    let response = Reflect::get(credential, &"response".into()).map_err(failure)?;
    let data = Reflect::get(&response, &"authenticatorData".into()).map_err(failure)?;
    let data = Uint8Array::new(&data).to_vec();
    // The flags follow the 32-byte relying party id hash.
    match data.get(32) {
        Some(flags) if flags & USER_VERIFIED != 0 => Ok(()),
        _ => Err(ServiceError::Denied),
    }
}

fn random(len: u32) -> Result<Uint8Array, JsValue> {
    let bytes = Uint8Array::new_with_length(len);
    let crypto = Reflect::get(&js_sys::global(), &"crypto".into())?;
    let fill: js_sys::Function = Reflect::get(&crypto, &"getRandomValues".into())?.dyn_into()?;
    fill.call1(&crypto, &bytes)?;
    Ok(bytes)
}

fn object(entries: &[(&str, JsValue)]) -> Result<Object, JsValue> {
    let object = Object::new();
    for (key, value) in entries {
        Reflect::set(&object, &(*key).into(), value)?;
    }
    Ok(object)
}

/// The options that create a credential on the platform authenticator.
fn creation(reason: &str, abort: &AbortController) -> Result<(Object, bool), JsValue> {
    let document = web_sys::window().and_then(|w| w.document());
    let host = web_sys::window()
        .and_then(|w| w.location().hostname().ok())
        .unwrap_or_default();
    let title = document.map(|d| d.title()).filter(|t| !t.is_empty());
    let name = title.unwrap_or_else(|| host.clone());
    let algorithms = Array::of2(
        &object(&[("type", "public-key".into()), ("alg", (-7).into())])?.into(),
        &object(&[("type", "public-key".into()), ("alg", (-257).into())])?.into(),
    );
    let user = object(&[
        ("id", random(16)?.into()),
        ("name", name.clone().into()),
        ("displayName", reason.into()),
    ])?;
    let public_key = object(&[
        ("challenge", random(32)?.into()),
        ("rp", object(&[("name", name.into())])?.into()),
        ("user", user.into()),
        ("pubKeyCredParams", algorithms.into()),
        (
            "authenticatorSelection",
            object(&[
                ("authenticatorAttachment", "platform".into()),
                ("userVerification", "required".into()),
                ("residentKey", "discouraged".into()),
            ])?
            .into(),
        ),
        ("attestation", "none".into()),
        ("timeout", TIMEOUT.into()),
    ])?;
    let options = object(&[
        ("publicKey", public_key.into()),
        ("signal", abort.signal().into()),
    ])?;
    Ok((options, true))
}

/// The options that ask for an assertion of the credential `id`.
fn assertion(id: &[u8], abort: &AbortController) -> Result<(Object, bool), JsValue> {
    let allowed: JsValue = object(&[
        ("type", "public-key".into()),
        ("id", Uint8Array::from(id).into()),
    ])?
    .into();
    let public_key = object(&[
        ("challenge", random(32)?.into()),
        ("allowCredentials", Array::of1(&allowed).into()),
        ("userVerification", "required".into()),
        ("timeout", TIMEOUT.into()),
    ])?;
    let options = object(&[
        ("publicKey", public_key.into()),
        ("signal", abort.signal().into()),
    ])?;
    Ok((options, false))
}

/// The service error a rejected browser call stands for.
fn failure(error: JsValue) -> ServiceError {
    if let Some(exception) = error.dyn_ref::<DomException>() {
        return match exception.name().as_str() {
            // Dismissed, timed out, or the credential is gone: the browser
            // does not say which.
            "NotAllowedError" | "AbortError" => ServiceError::Cancelled,
            "SecurityError" | "NotSupportedError" => ServiceError::Unsupported,
            _ => ServiceError::Failed(exception.message()),
        };
    }
    if let Some(error) = error.dyn_ref::<js_sys::Error>() {
        return ServiceError::Failed(error.message().into());
    }
    ServiceError::Failed(error.as_string().unwrap_or_else(|| format!("{error:?}")))
}
