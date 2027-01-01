#![cfg(windows)]

use open_coroutine::{Config, init, shutdown};
use std::io::Read;
use std::net::{TcpListener, TcpStream};
use std::sync::Once;
use std::time::{Duration, Instant};

static INIT: Once = Once::new();

fn ensure_init() {
    INIT.call_once(|| init(Config::single()));
}

// A non-blocking socket must observe WSAEWOULDBLOCK immediately; the IOCP
// data plane must not submit an overlapped op and suspend the caller.
#[test]
fn nonblocking_recv_returns_would_block() -> std::io::Result<()> {
    ensure_init();
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let mut client = TcpStream::connect(listener.local_addr()?)?;
    client.set_nonblocking(true)?;
    client.set_read_timeout(Some(Duration::from_secs(2)))?;

    let start = Instant::now();
    let mut buf = [0u8; 8];
    let err = client
        .read(&mut buf)
        .expect_err("recv on an idle non-blocking socket must fail");
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::WouldBlock,
        "unexpected error: {err:?}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(1),
        "recv blocked for {:?} instead of returning WouldBlock",
        start.elapsed()
    );
    shutdown();
    Ok(())
}
