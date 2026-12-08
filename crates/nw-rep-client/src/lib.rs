// SPDX-License-Identifier: AGPL-3.0-or-later
//! `nw-rep-client` (M3 spec section 8): the client side of the game's wire and nothing more.
//! [`login`] walks the HTTPS routes up to the login queue's signed token; [`rep`] is the REP
//! connection with no sockets (DTLS, the carrier, the V3 registration and ping echo); [`udp`]
//! runs it over a UDP socket. It holds no game rule: the test client and the retail bot build
//! their play on it.

pub mod login;
pub mod rep;
#[cfg(any(test, feature = "test-util"))]
pub mod test_support;
pub mod udp;
