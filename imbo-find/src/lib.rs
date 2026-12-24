//! Finds chat messages, files and names by any part of them, by pinyin, and through a typo.
//!
//! One set of rules for the server, the desktop app and the phone: [`Query`] says what counts as
//! found and how well, [`Parts`] finds it among hundreds of thousands of messages.

mod fold;
mod query;
mod simd;
mod stream;
pub mod table;

/// The terms that the data behind this crate comes under. Every program built with it has to show
/// them somewhere.
pub const NOTICE: &str = concat!(
    include_str!("../../NOTICE"),
    "\n\n",
    include_str!("../../LICENSE")
);

pub use fold::{Unit, codes, units};
pub use query::{Mark, Query, utf16};
pub use stream::{Entry, Found, Part, Parts, Stream, Want, best, each, names};
