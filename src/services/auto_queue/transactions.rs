//! Service facade for the auto-queue writes whose run completion notice is staged in the same tx.
//! Entry points reach the existing DB transaction bodies only through these names.

mod completion;
mod consultation;
mod dispatch_failure;
mod entries;
mod phase_gates;
mod retry;

pub use completion::*;
pub(crate) use consultation::*;
pub use dispatch_failure::*;
pub use entries::*;
pub use phase_gates::*;
pub use retry::*;
