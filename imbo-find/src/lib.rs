//! Finds chat messages, files and names by any part of them, by pinyin, and through a typo.
//!
//! One set of rules for the server, the desktop app and the phone: [`Query`] says what counts as
//! found and how well, [`Parts`] finds it among hundreds of thousands of messages.

mod fold;
mod query;
mod simd;
mod stream;
pub mod table;

pub use fold::{Unit, codes, units};
pub use query::{Mark, Query};
pub use stream::{Entry, Found, Part, Parts, Stream, Want, best, names};
