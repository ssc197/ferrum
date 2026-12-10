//! `Link::end_channel` (protocol 17, the Vault relay's channel end): ended while one of its messages is partly written, the channel still
//! delivers that message whole (the peer's reassembly stays intact), then the last message,
//! then nothing; later sends fail; another channel keeps flowing.

use ferrum_remote_proto::msg::{self, Msg};
use ferrum_remote_proto::wire::Opaque;
use ferrum_remote_proto::{Handler, Link, LinkOptions};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};

/// Records every message and consumes nothing (the test gives credit back itself).
struct Record(Sender<(u32, Msg, u32)>);
impl Handler for Record {
    fn message(&self, _l: &Link, chan: u32, m: Msg, size: u32) {
        let _ = self.0.send((chan, m, size));
    }
    fn closed(&self, _: &str) {}
}

fn data(b: u8, n: usize) -> Msg {
    Msg::VaultRelayData(msg::VaultRelayData { data: Opaque(vec![b; n]) })
}

#[test]
fn ending_a_channel_mid_message_finishes_that_message_then_closed_then_nothing() {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let a = TcpStream::connect(l.local_addr().unwrap()).unwrap();
    let (b, _) = l.accept().unwrap();
    let (tx, rx) = channel();
    let sender = Link::start(a.try_clone().unwrap(), a, Arc::new(Record(channel().0)), LinkOptions::default()).unwrap();
    let peer = Link::start(b.try_clone().unwrap(), b, Arc::new(Record(tx)), LinkOptions::default()).unwrap();
    let chan = 0x8000_0001;
    for i in 0..30u8 {
        assert!(sender.send(chan, &data(i, 100_000)));
    }
    // the window fills: the sender stops in the middle of a message
    let end = Instant::now() + Duration::from_secs(10);
    let mut last = usize::MAX;
    loop {
        std::thread::sleep(Duration::from_millis(100));
        let now = sender.queued(chan);
        if now == last {
            break;
        }
        assert!(Instant::now() < end, "the window fills");
        last = now;
    }
    assert_ne!(sender.queued(chan) % 100_000, 0, "a message is partly written");
    let mut got: Vec<(u32, Msg, u32)> = Vec::new();
    while let Ok(x) = rx.recv_timeout(Duration::from_millis(100)) {
        got.push(x);
    }
    sender.end_channel(chan, &Msg::Closed(msg::Closed { reason: "ended".into() }));
    assert!(!sender.send(chan, &data(99, 10)), "later sends fail");
    // another channel is unaffected while this one has no credit
    assert!(sender.send(7, &data(98, 1000)));
    let (c7, m7, _) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
    assert_eq!(c7, 7);
    assert!(m7 == data(98, 1000));
    // credit arrives: the partly written message whole, then `Closed`, then nothing
    for (c, _, s) in &got {
        peer.consumed(*c, *s);
    }
    let mut rest = Vec::new();
    while let Ok((c, m, s)) = rx.recv_timeout(Duration::from_millis(500)) {
        assert_eq!(c, chan);
        peer.consumed(c, s);
        rest.push(m);
    }
    let n = got.len();
    assert_eq!(rest.len(), 2, "the partly written message, then Closed: {:?}", rest.iter().map(Msg::name).collect::<Vec<_>>());
    assert!(rest[0] == data(u8::try_from(n).unwrap(), 100_000), "the partly written message arrives whole and in order");
    assert!(matches!(rest[1], Msg::Closed(_)), "Closed last");
    assert_eq!(sender.queued(chan), 0);
}
