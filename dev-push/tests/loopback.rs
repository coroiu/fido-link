//! The real client against the board's protocol code, over TCP on this machine.

use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;

use dev_push::{connect, push, Error};
use ed25519_dalek::SigningKey;
use key_unit_logic::devupdate::{self, Hello, Image, Reply, Served, Stream, Target};

struct Tcp(TcpStream);

impl Stream for Tcp {
    type Error = io::Error;
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(buf)
    }
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.0.write_all(data)
    }
}

#[derive(Default)]
struct Flash {
    data: Vec<u8>,
    committed: bool,
}

struct Writer<'a>(&'a mut Flash);

impl Target for Flash {
    type Error = ();
    type Image<'a> = Writer<'a>;
    fn begin(&mut self, _: u32) -> Result<Writer<'_>, ()> {
        Ok(Writer(self))
    }
}

impl Image for Writer<'_> {
    type Error = ();
    fn write(&mut self, data: &[u8]) -> Result<(), ()> {
        self.0.data.extend_from_slice(data);
        Ok(())
    }
    fn commit(self) -> Result<(), ()> {
        self.0.committed = true;
        Ok(())
    }
}

fn exchange(client_key: u8, image: &[u8]) -> (Result<(), Error>, Option<Served>, Flash) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let board = thread::spawn(move || {
        let mut stream = Tcp(listener.accept().unwrap().0);
        let mut flash = Flash::default();
        let hello = Hello {
            slot: 0,
            trial: false,
            boot_id: [9; 4],
            nonce: [3; 32],
        };
        let served = devupdate::serve(
            &mut stream,
            &mut flash,
            &SigningKey::from_bytes(&[1; 32]).verifying_key(),
            &hello,
            false,
            &mut [0; 4096],
            &mut || true,
        );
        (served.ok(), flash)
    });
    let (mut stream, hello) = connect(address).unwrap();
    let key = SigningKey::from_bytes(&[client_key; 32]);
    let result = push(&mut stream, &hello, &key, image);
    drop(stream);
    let (served, flash) = board.join().unwrap();
    (result, served, flash)
}

#[test]
fn a_large_image_arrives_whole() {
    let image: Vec<u8> = (0..2_000_000u32).map(|i| (i % 251) as u8).collect();
    let (result, served, flash) = exchange(1, &image);
    result.unwrap();
    assert_eq!(served, Some(Served::Installed));
    assert!(flash.committed);
    assert_eq!(flash.data, image);
}

#[test]
fn the_wrong_key_is_refused() {
    let (result, served, flash) = exchange(2, &[0xE9; 100]);
    assert!(matches!(result, Err(Error::Refused(Reply::BadSignature))));
    assert_eq!(served, None);
    assert!(flash.data.is_empty() && !flash.committed);
}
