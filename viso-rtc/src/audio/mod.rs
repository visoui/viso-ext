//! A call's sound: captured, converted to the codec's rate and framed,
//! encoded and sent; received, put in order and played out on time.

pub(crate) mod engine;
mod jitter;
mod opus;
mod resample;
mod ring;
mod stretch;
pub(crate) mod track;
