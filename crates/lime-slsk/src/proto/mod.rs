//! Message codecs. Every message type implements both directions so the
//! in-process mock server/peers in the tests speak the same codec.

pub mod peer;
pub mod server;

pub use peer::{DistribMessage, PeerInit, PeerMessage};
pub use server::{FromServer, PossibleParent, ToServer};
