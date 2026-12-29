//! ParchBeam: LAN transfer of `.pbar` archives between machines.
//!
//! Transport is QUIC (via quinn + rustls) with mDNS discovery
//! ([`crate::beam::discovery`]). Endpoints authenticate each other with an
//! X25519 ephemeral key exchange and a user-verified SAS
//! ([`crate::beam::crypto`]); the archive stream itself is forwarded from
//! disk (for existing `.pbar` files) through the [`crate::beam::sender`]
//! `ChunkSource` abstraction, which also allows future live streaming.
//!
//! See `docs/parchbeam.md` for the wire protocol reference.

pub mod crypto;
pub mod discovery;
pub mod messages;
pub mod receiver;
pub mod run;
pub mod sender;
pub mod session;
pub mod transport;
pub mod ui;
