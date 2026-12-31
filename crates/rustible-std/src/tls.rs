//! The TLS crypto provider, chosen in one place.
//!
//! Rustible uses [`ring`](https://crates.io/crates/ring), reached through
//! rustls's own `ring` feature, and it is the only provider in the tree: there
//! is no fallback and no runtime downgrade.
//!
//! `ring` compiles a small amount of C, which is why a C toolchain exists in
//! the dependency rule at all — zig, fetched by `rustible` (vision 5.3, M8).
//! What that
//! buys is runtime CPU feature detection: ring dispatches on CPUID and falls
//! back to baseline x86-64 code, so a playbook binary runs on any x86-64 or
//! aarch64 machine rather than requiring a fixed instruction-set floor. The
//! provider Rustible used before this one, `rustls-graviola`, asserted its
//! extensions instead and aborted mid-handshake on anything older than Intel
//! Broadwell or AMD Zen; `docs/plan/reports/C-TOOLCHAIN-SPIKE.md` measures
//! both. Nothing here needs a CPU pre-flight, and there is none.
//!
//! The compiler requirement is a *build-time* one, on the operator's machine,
//! and it is zig's: every playbook build goes through `cargo-zigbuild`, and
//! `rustible` fetches the pinned zig into its own cache, so nobody chooses a
//! compiler or exports an environment variable by hand.
//!
//! ## Using it from a collection
//!
//! A collection that talks HTTP should use
//! [`http::Request::send`](crate::http::Request::send), which already uses
//! this provider and adds the redirect, secret and size policy of
//! `rustible_std::http`; that is what `rustible-github` does. A collection
//! that needs its own `ureq` agent anyway depends on ureq without its default
//! features, which since 3.6.0 bring in `aws-lc-rs`, a bundled C library,
//! instead of `ring`:
//!
//! ```toml
//! ureq = { version = "3", default-features = false, features = ["rustls-no-provider", "rustls-webpki-roots"] }
//! ```
//!
//! and makes one call, when the agent is built. There is nothing to do per
//! request.
//!
//! ```no_run
//! use rustible_std::tls;
//!
//! let agent = ureq::Agent::config_builder()
//!     .tls_config(
//!         ureq::tls::TlsConfig::builder()
//!             .unversioned_rustls_crypto_provider(tls::provider())
//!             .build(),
//!     )
//!     .build();
//! # let _: ureq::Agent = agent.into();
//! ```

use std::sync::Arc;

/// The crypto provider every Rustible HTTPS request uses.
///
/// `rustible_std::http` calls this, and `rustible-github` sends through
/// `rustible_std::http`, so the two cannot drift apart on which crypto they
/// speak; a third-party collection with an agent of its own should call it
/// too rather than naming a provider of its own.
// rustls deprecates `ring`'s provider since 0.23.48, for having no
// post-quantum key exchange, and ureq 3.6 needs that version. It works as it
// did, and `ring` is still the choice the module docs explain.
#[allow(deprecated)]
pub fn provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Building the provider works and it offers cipher suites to negotiate
    /// with. Cheap, but it is the one thing that would break silently if the
    /// `ring` feature were dropped from the `rustls` entry: without a provider
    /// the failure would surface much later, as a handshake error.
    #[test]
    fn the_provider_builds_and_has_cipher_suites() {
        let p = provider();
        assert!(!p.cipher_suites.is_empty());
        assert!(!p.kx_groups.is_empty());
    }
}
