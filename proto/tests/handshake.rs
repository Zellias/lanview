use proto::{ServerMsg, keys, secure::*};
use std::net::{TcpListener, TcpStream};

#[test]
fn pin_then_token_then_wrong_pin() {
    let dir = std::env::temp_dir().join(format!("lanview-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    unsafe { std::env::set_var("HOME", &dir) };

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let host = std::thread::spawn(move || {
        let mut results = vec![];
        for _ in 0..3 {
            let (s, _) = listener.accept().unwrap();
            results.push(host_accept(s, Some("123456")).map(|h| h.paired_now));
        }
        results
    });

    // 1) wrong PIN must fail on the client side
    assert!(client_connect_pin(TcpStream::connect(addr).unwrap(), "000000").is_err());

    // 2) right PIN pairs and yields a token
    let mut c = client_connect_pin(TcpStream::connect(addr).unwrap(), "123456").unwrap();
    let (id, token) = match c.reader.recv::<ServerMsg>().unwrap() {
        ServerMsg::NewToken { id, token } => (id, token),
        other => panic!("{other:?}"),
    };
    keys::save_viewer_token("test", id, token).unwrap();
    drop(c);

    // 3) reconnect with the token only
    let (id, token) = keys::load_viewer_token("test").unwrap();
    client_connect_token(TcpStream::connect(addr).unwrap(), id, token).unwrap();

    let r = host.join().unwrap();
    assert!(r[0].is_err());
    assert_eq!(*r[1].as_ref().unwrap(), true);
    assert_eq!(*r[2].as_ref().unwrap(), false);
}
