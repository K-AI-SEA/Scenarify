//! With the `https` feature a fixture's client speaks TLS. Without it reqwest refuses the address before it connects.

use std::io::Read;
use std::net::TcpListener;
use std::thread;

use scenarify::{Fixture, FixtureOptions, block_on};

#[test]
fn an_https_address_is_answered_with_a_tls_handshake() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let address = format!("https://{}/", listener.local_addr().expect("its address"));
    let first_byte = thread::spawn(move || {
        let mut byte = [0];
        listener.accept().expect("a connection").0.read_exact(&mut byte).expect("a byte");
        byte[0]
    });

    let fixture = Fixture::unstarted(FixtureOptions::default()).expect("a fixture");
    // The other side hangs up on the handshake.
    assert!(block_on(async { fixture.http().get(address).send().await }).is_err());
    assert_eq!(first_byte.join().expect("a byte"), 0x16, "a TLS handshake record");
}
