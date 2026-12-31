//! See `../../bridge-core/tests/fake_authenticator`.

#[path = "../../bridge-core/tests/fake_authenticator/mod.rs"]
mod fake_authenticator;

pub use fake_authenticator::*;

pub mod oath;
