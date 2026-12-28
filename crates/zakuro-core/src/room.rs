use std::collections::VecDeque;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

pub type Mac = [u8; 6];
pub const BROADCAST: Mac = [0xFF; 6];
pub const DEFAULT_PORT: u16 = 24873;
const VERSION: u32 = 1;
const LARGEST: usize = 64 * 1024;
const PATIENCE: Duration = Duration::from_secs(5);
const UNSEATED_LIMIT: usize = 64;
const STALL: Duration = Duration::from_secs(2);
const NICKNAME_LIMIT: usize = 40;
const GAME_LIMIT: usize = 64;
const INBOX_LIMIT: usize = 4 * 1024 * 1024;
const QUEUE_LIMIT: usize = INBOX_LIMIT;
const LIST_RESERVE: usize = 4 * LARGEST;
const OVERHEAD: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub nickname: String,
    pub mac: Mac,
    pub game: String,
}

#[derive(Serialize, Deserialize)]
enum ToRoom {
    Hello { version: u32, nickname: String, password: String },
    Playing(String),
    Packet { to: Mac, body: Vec<u8> },
}

#[derive(Serialize, Deserialize)]
enum FromRoom {
    Welcome { mac: Mac, name: String },
    Refused(String),
    Members(Vec<Member>),
    Packet { from: Mac, body: Vec<u8> },
}

fn frame<T: Serialize>(message: &T) -> std::io::Result<Vec<u8>> {
    let body = postcard::to_allocvec(message).map_err(std::io::Error::other)?;
    if body.len() > LARGEST {
        return Err(std::io::Error::other("a message too large for a room"));
    }
    let mut framed = Vec::with_capacity(4 + body.len());
    framed.extend_from_slice(&(body.len() as u32).to_le_bytes());
    framed.extend_from_slice(&body);
    Ok(framed)
}

fn write<T: Serialize>(stream: &mut impl Write, message: &T) -> std::io::Result<()> {
    stream.write_all(&frame(message)?)
}

fn read<T: DeserializeOwned>(stream: &mut impl Read) -> std::io::Result<T> {
    let mut length = [0u8; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_le_bytes(length) as usize;
    if length > LARGEST {
        return Err(std::io::Error::other("a message too large for a room"));
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body)?;
    postcard::from_bytes(&body).map_err(std::io::Error::other)
}

pub struct Server {
    port: u16,
    stop: Arc<AtomicBool>,
    seats: Arc<Mutex<Seats>>,
}

struct Seats {
    name: String,
    password: String,
    most: usize,
    taken: Vec<Seat>,
    next: u32,
}

struct Seat {
    member: Member,
    queue: Sender<Arc<[u8]>>,
    waiting: Arc<AtomicUsize>,
    stream: TcpStream,
}

impl Seat {
    fn give(&self, framed: &Arc<[u8]>, limit: usize) -> bool {
        let cost = framed.len() + OVERHEAD;
        if self.waiting.load(Ordering::Relaxed) + cost > limit {
            return false;
        }
        self.waiting.fetch_add(cost, Ordering::Relaxed);
        self.queue.send(framed.clone()).is_ok()
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

impl Seats {
    fn members(&self) -> Vec<Member> {
        self.taken.iter().map(|seat| seat.member.clone()).collect()
    }

    fn remove(&mut self, gone: impl Fn(&Seat) -> bool) {
        let before = self.taken.len();
        self.taken.retain(|seat| !gone(seat));
        if self.taken.len() < before {
            self.announce();
        }
    }

    fn announce(&mut self) {
        let Ok(framed) = frame(&FromRoom::Members(self.members())) else { return };
        let framed: Arc<[u8]> = framed.into();
        let before = self.taken.len();
        self.taken.retain(|seat| seat.give(&framed, QUEUE_LIMIT + LIST_RESERVE));
        if self.taken.len() < before {
            self.announce();
        }
    }
}

struct Unseated(Arc<AtomicUsize>);

impl Drop for Unseated {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

fn send(mut stream: TcpStream, queue: Receiver<Arc<[u8]>>, waiting: Arc<AtomicUsize>, seats: Arc<Mutex<Seats>>) {
    for framed in queue {
        waiting.fetch_sub(framed.len() + OVERHEAD, Ordering::Relaxed);
        let deadline = Instant::now() + STALL;
        let mut left = &framed[..];
        while !left.is_empty() && Instant::now() < deadline {
            match stream.write(left) {
                Ok(0) => break,
                Ok(written) => left = &left[written..],
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        if !left.is_empty() {
            let _ = stream.shutdown(Shutdown::Both);
            if let Ok(mut room) = seats.lock() {
                room.remove(|seat| Arc::ptr_eq(&seat.waiting, &waiting));
            }
            break;
        }
    }
}

fn tidy(game: &str) -> String {
    let mut game: String = game.chars().filter(|c| !c.is_control()).collect();
    let mut end = game.len().min(GAME_LIMIT);
    while !game.is_char_boundary(end) {
        end -= 1;
    }
    game.truncate(end);
    game
}

impl Server {
    pub fn start(port: u16, name: &str, password: &str, most: usize) -> std::io::Result<Server> {
        Server::start_on(Ipv4Addr::UNSPECIFIED, port, name, password, most)
    }

    pub fn start_on(ip: Ipv4Addr, port: u16, name: &str, password: &str, most: usize) -> std::io::Result<Server> {
        let listener = TcpListener::bind((ip, port))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let stop = Arc::new(AtomicBool::new(false));
        let seats = Arc::new(Mutex::new(Seats {
            name: name.to_owned(),
            password: password.to_owned(),
            most: most.max(2),
            taken: Vec::new(),
            next: 1,
        }));
        let (stopping, room) = (stop.clone(), seats.clone());
        let waiting = Arc::new(AtomicUsize::new(0));
        std::thread::Builder::new().name("room".into()).spawn(move || {
            while !stopping.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, address)) => {
                        let unseated = Unseated(waiting.clone());
                        if waiting.fetch_add(1, Ordering::Relaxed) >= UNSEATED_LIMIT {
                            continue;
                        }
                        let (stopping, room) = (stopping.clone(), room.clone());
                        let _ = std::thread::Builder::new()
                            .name("room member".into())
                            .spawn(move || seat(stream, address.to_string(), &room, &stopping, unseated));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(50)),
                    Err(error) => {
                        log::warn!("the room stopped taking members, {error}");
                        break;
                    }
                }
            }
        })?;
        log::info!("room {name} open on port {port}");
        Ok(Server { port, stop, seats })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn members(&self) -> Vec<Member> {
        self.seats.lock().map(|seats| seats.members()).unwrap_or_default()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Ok(mut seats) = self.seats.lock() {
            seats.taken.clear();
        }
    }
}

struct Until<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
}

impl Read for Until<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(std::io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        let mut stream = self.stream;
        stream.read(buffer)
    }
}

fn seat(mut stream: TcpStream, address: String, seats: &Arc<Mutex<Seats>>, stop: &AtomicBool, unseated: Unseated) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let hello = read(&mut Until { stream: &stream, deadline: Instant::now() + PATIENCE });
    let Ok(ToRoom::Hello { version, nickname, password }) = hello else { return };
    drop(unseated);
    let _ = stream.set_read_timeout(None);
    let _ = stream.set_write_timeout(Some(STALL));
    let (Ok(writer), Ok(seated)) = (stream.try_clone(), stream.try_clone()) else { return };
    let (queue, outgoing) = channel();
    let waiting = Arc::new(AtomicUsize::new(0));
    let (queued, room) = (waiting.clone(), seats.clone());
    if std::thread::Builder::new().name("room writing".into()).spawn(move || send(writer, outgoing, queued, room)).is_err() {
        return;
    }
    let mac = {
        let Ok(mut room) = seats.lock() else { return };
        let refusal = if version != VERSION {
            Some("the room is for another version of Zakuro".to_owned())
        } else if nickname.len() > NICKNAME_LIMIT || nickname.chars().any(char::is_control) {
            Some(format!("the nickname is longer than {NICKNAME_LIMIT} bytes or has control characters"))
        } else if !room.password.is_empty() && password != room.password {
            Some("the password is wrong".to_owned())
        } else if room.taken.len() >= room.most {
            Some("the room is full".to_owned())
        } else if room.taken.iter().any(|seat| seat.member.nickname == nickname) {
            Some("someone in the room has that nickname".to_owned())
        } else {
            None
        };
        if let Some(reason) = refusal {
            drop(room);
            let _ = write(&mut stream, &FromRoom::Refused(reason));
            return;
        }
        let number = room.next;
        room.next += 1;
        let mac = [0x02, 0x5A, 0x4B, (number >> 16) as u8, (number >> 8) as u8, number as u8];
        let Ok(welcome) = frame(&FromRoom::Welcome { mac, name: room.name.clone() }) else { return };
        let seat = Seat { member: Member { nickname: nickname.clone(), mac, game: String::new() }, queue, waiting, stream: seated };
        if !seat.give(&welcome.into(), QUEUE_LIMIT) {
            return;
        }
        room.taken.push(seat);
        room.announce();
        mac
    };
    log::info!("{nickname} joined the room from {address}");
    'member: while !stop.load(Ordering::Relaxed) {
        let Ok(message) = read::<ToRoom>(&mut stream) else { break };
        let Ok(mut room) = seats.lock() else { break };
        if !room.taken.iter().any(|seat| seat.member.mac == mac) {
            break;
        }
        match message {
            ToRoom::Packet { to, body } => {
                let Ok(packet) = frame(&FromRoom::Packet { from: mac, body }) else { break };
                let packet: Arc<[u8]> = packet.into();
                if to == BROADCAST {
                    for seat in room.taken.iter().filter(|seat| seat.member.mac != mac) {
                        seat.give(&packet, QUEUE_LIMIT);
                    }
                    continue;
                }
                while to != mac && room.taken.iter().find(|seat| seat.member.mac == to).is_some_and(|seat| !seat.give(&packet, QUEUE_LIMIT)) {
                    drop(room);
                    std::thread::sleep(Duration::from_millis(5));
                    room = match seats.lock() {
                        Ok(room) => room,
                        Err(_) => break 'member,
                    };
                    if stop.load(Ordering::Relaxed) || !room.taken.iter().any(|seat| seat.member.mac == mac) {
                        break 'member;
                    }
                }
            }
            ToRoom::Playing(game) => {
                if let Some(seat) = room.taken.iter_mut().find(|seat| seat.member.mac == mac) {
                    seat.member.game = tidy(&game);
                }
                room.announce();
            }
            ToRoom::Hello { .. } => {}
        }
    }
    if let Ok(mut room) = seats.lock() {
        room.remove(|seat| seat.member.mac == mac);
    }
    log::info!("{nickname} left the room");
}

struct Shared {
    mac: Mac,
    room: String,
    open: AtomicBool,
    members: Mutex<Vec<Member>>,
    inbox: Mutex<VecDeque<(Mac, Vec<u8>)>>,
}

pub struct Connection {
    stream: TcpStream,
    outbox: Sender<ToRoom>,
    shared: Arc<Shared>,
}

impl Connection {
    pub fn join(address: &str, nickname: &str, password: &str) -> Result<Connection, String> {
        let target = address
            .to_socket_addrs()
            .map_err(|error| format!("{address} is not an address, {error}"))?
            .next()
            .ok_or_else(|| format!("{address} is not an address"))?;
        let mut stream = TcpStream::connect_timeout(&target, PATIENCE).map_err(|error| format!("could not reach {address}, {error}"))?;
        let _ = stream.set_nodelay(true);
        let hello = ToRoom::Hello { version: VERSION, nickname: nickname.to_owned(), password: password.to_owned() };
        write(&mut stream, &hello).map_err(|error| format!("could not greet the room, {error}"))?;
        stream.set_read_timeout(Some(PATIENCE)).map_err(|error| error.to_string())?;
        let (mac, room) = match read::<FromRoom>(&mut stream) {
            Ok(FromRoom::Welcome { mac, name }) => (mac, name),
            Ok(FromRoom::Refused(reason)) => return Err(format!("the room turned you away, {reason}")),
            Ok(_) => return Err("the room answered something else".into()),
            Err(error) => return Err(format!("the room did not answer, {error}")),
        };
        stream.set_read_timeout(None).map_err(|error| error.to_string())?;
        let shared = Arc::new(Shared {
            mac,
            room,
            open: AtomicBool::new(true),
            members: Mutex::new(Vec::new()),
            inbox: Mutex::new(VecDeque::new()),
        });

        let (outbox, outgoing) = channel::<ToRoom>();
        let mut writer = stream.try_clone().map_err(|error| error.to_string())?;
        let sending = shared.clone();
        std::thread::Builder::new()
            .name("room sending".into())
            .spawn(move || {
                for message in outgoing {
                    if write(&mut writer, &message).is_err() {
                        sending.open.store(false, Ordering::Relaxed);
                        break;
                    }
                }
            })
            .map_err(|error| error.to_string())?;
        let mut reader = stream.try_clone().map_err(|error| error.to_string())?;
        let receiving = shared.clone();
        std::thread::Builder::new()
            .name("room receiving".into())
            .spawn(move || {
                while let Ok(message) = read::<FromRoom>(&mut reader) {
                    match message {
                        FromRoom::Members(members) => {
                            if let Ok(mut known) = receiving.members.lock() {
                                *known = members;
                            }
                        }
                        FromRoom::Packet { from, body } => {
                            if let Ok(mut inbox) = receiving.inbox.lock() {
                                let mut bytes = body.len() + inbox.iter().map(|(_, body)| body.len()).sum::<usize>();
                                while bytes > INBOX_LIMIT || inbox.len() >= 4096 {
                                    let Some((_, oldest)) = inbox.pop_front() else { break };
                                    bytes -= oldest.len();
                                }
                                inbox.push_back((from, body));
                            }
                        }
                        FromRoom::Welcome { .. } | FromRoom::Refused(_) => {}
                    }
                }
                receiving.open.store(false, Ordering::Relaxed);
                log::info!("left the room");
            })
            .map_err(|error| error.to_string())?;
        log::info!("joined the room {} as {nickname}", shared.room);
        Ok(Connection { stream, outbox, shared })
    }

    pub fn room(&self) -> &str {
        &self.shared.room
    }

    pub fn mac(&self) -> Mac {
        self.shared.mac
    }

    pub fn open(&self) -> bool {
        self.shared.open.load(Ordering::Relaxed)
    }

    pub fn members(&self) -> Vec<Member> {
        self.shared.members.lock().map(|members| members.clone()).unwrap_or_default()
    }

    pub fn playing(&self, game: &str) {
        let _ = self.outbox.send(ToRoom::Playing(game.to_owned()));
    }

    pub fn link(&self) -> Link {
        if let Ok(mut inbox) = self.shared.inbox.lock() {
            inbox.clear();
        }
        Link { outbox: self.outbox.clone(), shared: self.shared.clone() }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shared.open.store(false, Ordering::Relaxed);
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[derive(Clone)]
pub struct Link {
    outbox: Sender<ToRoom>,
    shared: Arc<Shared>,
}

impl Link {
    pub fn mac(&self) -> Mac {
        self.shared.mac
    }

    pub fn open(&self) -> bool {
        self.shared.open.load(Ordering::Relaxed)
    }

    pub fn send(&self, to: Mac, body: Vec<u8>) {
        let _ = self.outbox.send(ToRoom::Packet { to, body });
    }

    pub fn members(&self) -> Vec<Mac> {
        self.shared.members.lock().map(|members| members.iter().map(|member| member.mac).collect()).unwrap_or_default()
    }

    pub fn receive(&self) -> Vec<(Mac, Vec<u8>)> {
        self.shared.inbox.lock().map(|mut inbox| inbox.drain(..).collect()).unwrap_or_default()
    }

    pub fn pair() -> (Link, Link) {
        let make = |mac: Mac| {
            Arc::new(Shared {
                mac,
                room: "pair".into(),
                open: AtomicBool::new(true),
                members: Mutex::new(Vec::new()),
                inbox: Mutex::new(VecDeque::new()),
            })
        };
        let (first, second) = (make([0x02, 0x5A, 0x4B, 0, 0, 1]), make([0x02, 0x5A, 0x4B, 0, 0, 2]));
        let carry = |from: Arc<Shared>, to: Arc<Shared>| {
            let (outbox, outgoing) = channel::<ToRoom>();
            std::thread::spawn(move || {
                for message in outgoing {
                    if let ToRoom::Packet { to: address, body } = message {
                        if address == BROADCAST || address == to.mac {
                            if let Ok(mut inbox) = to.inbox.lock() {
                                inbox.push_back((from.mac, body));
                            }
                        }
                    }
                }
            });
            outbox
        };
        let first_link = Link { outbox: carry(first.clone(), second.clone()), shared: first.clone() };
        let second_link = Link { outbox: carry(second.clone(), first.clone()), shared: second };
        (first_link, second_link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_room_passes_packets_between_members() {
        let server = Server::start_on(Ipv4Addr::LOCALHOST, 0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let first = Connection::join(&address, "first", "").unwrap();
        let second = Connection::join(&address, "second", "").unwrap();
        assert_ne!(first.mac(), second.mac());
        assert!(Connection::join(&address, "first", "").is_err(), "a nickname taken");

        let (to_first, to_second) = (first.link(), second.link());
        to_first.send(second.mac(), b"hello".to_vec());
        to_second.send(BROADCAST, b"all".to_vec());
        let wait = |link: &Link| {
            for _ in 0..200 {
                let got = link.receive();
                if !got.is_empty() {
                    return got;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Vec::new()
        };
        assert_eq!(wait(&to_second), vec![(first.mac(), b"hello".to_vec())]);
        assert_eq!(wait(&to_first), vec![(second.mac(), b"all".to_vec())]);
        for _ in 0..200 {
            if first.members().len() == 2 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(first.members().len(), 2);
        drop(second);
        for _ in 0..200 {
            if first.members().len() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(server.members().len(), 1);
    }

    fn until(what: impl Fn() -> bool) -> bool {
        for _ in 0..1000 {
            if what() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    fn raw_member(address: &str, nickname: &str) -> TcpStream {
        let mut stream = TcpStream::connect(address).unwrap();
        write(&mut stream, &ToRoom::Hello { version: VERSION, nickname: nickname.into(), password: String::new() }).unwrap();
        stream.set_read_timeout(Some(PATIENCE)).unwrap();
        assert!(matches!(read::<FromRoom>(&mut stream), Ok(FromRoom::Welcome { .. })));
        stream
    }

    #[test]
    fn long_names_do_not_break_the_room() {
        let server = Server::start_on(Ipv4Addr::LOCALHOST, 0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        assert!(Connection::join(&address, &"n".repeat(NICKNAME_LIMIT + 1), "").is_err());
        assert!(Connection::join(&address, "bell\u{7}", "").is_err());
        let _longest = Connection::join(&address, &"\u{1F600}".repeat(10), "").unwrap();
        let watcher = Connection::join(&address, "watcher", "").unwrap();
        let mut raw = raw_member(&address, "raw");
        write(&mut raw, &ToRoom::Playing("\u{1}".to_owned() + &"g".repeat(65000))).unwrap();
        let cut = "g".repeat(GAME_LIMIT);
        assert!(until(|| watcher.members().iter().any(|member| member.game == cut)));
        assert!(watcher.open());
        assert_eq!(tidy(&("a".to_owned() + &"\u{e9}".repeat(GAME_LIMIT))).len(), GAME_LIMIT - 1);
        assert!(write(&mut Vec::new(), &FromRoom::Packet { from: BROADCAST, body: vec![0; LARGEST] }).is_err());
    }

    #[test]
    fn a_member_that_never_reads_does_not_freeze_the_room() {
        let server = Server::start_on(Ipv4Addr::LOCALHOST, 0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let _stuck = raw_member(&address, "stuck");
        let sender = Connection::join(&address, "sender", "").unwrap();
        let link = sender.link();
        for _ in 0..400 {
            link.send(BROADCAST, vec![0; 60_000]);
        }
        std::thread::sleep(Duration::from_millis(300));
        let started = std::time::Instant::now();
        let third = Connection::join(&address, "third", "");
        assert!(third.is_ok(), "{:?}", third.err());
        assert!(started.elapsed() < Duration::from_secs(10));
        assert!(until(|| server.members().iter().all(|member| member.nickname != "stuck")));
    }

    #[test]
    fn a_member_that_reads_slowly_does_not_hold_up_the_room() {
        let server = Server::start_on(Ipv4Addr::LOCALHOST, 0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let mut slow = raw_member(&address, "slow");
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let reading = std::thread::spawn(move || {
            let mut some = [0u8; 64];
            while !stop.load(Ordering::Relaxed) && slow.read(&mut some).is_ok_and(|read| read > 0) {
                std::thread::sleep(Duration::from_millis(300));
            }
        });
        let sender = Connection::join(&address, "sender", "").unwrap();
        let link = sender.link();
        for _ in 0..400 {
            link.send(BROADCAST, vec![0; 60_000]);
        }
        std::thread::sleep(Duration::from_millis(300));
        let started = std::time::Instant::now();
        let third = Connection::join(&address, "third", "");
        assert!(third.is_ok(), "{:?}", third.err());
        assert!(started.elapsed() < STALL / 2, "joining took {:?}", started.elapsed());
        let third = third.unwrap();
        let third = third.link();
        assert!(until(|| {
            link.send(third.mac(), b"after".to_vec());
            third.receive().iter().any(|(from, body)| *from == link.mac() && body == b"after")
        }));
        done.store(true, Ordering::Relaxed);
        reading.join().unwrap();
    }

    #[test]
    fn a_burst_of_small_packets_all_arrives() {
        let server = Server::start_on(Ipv4Addr::LOCALHOST, 0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let receiver = Connection::join(&address, "receiver", "").unwrap();
        let sender = Connection::join(&address, "sender", "").unwrap();
        let link = sender.link();
        let packet = |number: u16| number.to_le_bytes().repeat(700);
        for number in 0..2000 {
            link.send(receiver.mac(), packet(number));
        }
        let inbox = &receiver.shared.inbox;
        assert!(until(|| inbox.lock().unwrap().len() >= 2000), "{}", inbox.lock().unwrap().len());
        assert!(inbox.lock().unwrap().iter().map(|(_, body)| body.clone()).eq((0..2000).map(packet)));
    }

    #[test]
    fn a_large_transfer_to_a_slow_member_arrives_whole() {
        let server = Server::start_on(Ipv4Addr::LOCALHOST, 0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let mut slow = raw_member(&address, "slow");
        let sender = Connection::join(&address, "sender", "").unwrap();
        let link = sender.link();
        let to = server.members()[0].mac;
        let pieces = (3 * QUEUE_LIMIT / (32 * 1024) + 1) as u32;
        for number in 0..pieces {
            link.send(to, number.to_le_bytes().repeat(8 * 1024));
        }
        let mut next = 0;
        while next < pieces {
            if let FromRoom::Packet { body, .. } = read(&mut slow).unwrap() {
                assert!(body == next.to_le_bytes().repeat(8 * 1024), "piece {next} is not the one due");
                next += 1;
                std::thread::sleep(Duration::from_millis(3));
            }
        }
    }

    #[test]
    fn a_waiting_sender_does_not_hold_up_the_room() {
        let server = Server::start_on(Ipv4Addr::LOCALHOST, 0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let _full = raw_member(&address, "full");
        let to = server.members()[0].mac;
        let sender = Connection::join(&address, "sender", "").unwrap();
        let other = Connection::join(&address, "other", "").unwrap();
        let (link, to_other) = (sender.link(), other.link());
        for _ in 0..400 {
            link.send(to, vec![0; 60_000]);
        }
        std::thread::sleep(Duration::from_millis(300));
        let started = std::time::Instant::now();
        let third = Connection::join(&address, "third", "").unwrap();
        let to_third = third.link();
        to_other.send(to_third.mac(), b"talk".to_vec());
        assert!(until(|| to_third.receive().iter().any(|(_, body)| body == b"talk")));
        assert!(started.elapsed() < STALL / 2, "took {:?}", started.elapsed());
        assert!(server.members().iter().any(|member| member.nickname == "full"), "nothing was waited on");
        link.send(to_other.mac(), b"after".to_vec());
        assert!(until(|| to_other.receive().iter().any(|(_, body)| body == b"after")));
    }

    #[test]
    fn silent_connections_are_capped() {
        let server = Server::start_on(Ipv4Addr::LOCALHOST, 0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let started = std::time::Instant::now();
        let silent: Vec<TcpStream> = (0..80).map(|_| TcpStream::connect(&address).unwrap()).collect();
        for stream in &silent {
            stream.set_read_timeout(Some(Duration::from_millis(10))).unwrap();
        }
        let closed = || {
            let gone = |mut stream: &TcpStream| match stream.read(&mut [0u8; 1]) {
                Ok(_) => true,
                Err(error) => !matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut),
            };
            silent.iter().filter(|stream| gone(stream)).count()
        };
        assert!(until(|| closed() >= 80 - UNSEATED_LIMIT));
        assert!(started.elapsed() < PATIENCE, "the extra connections waited out PATIENCE");
        drop(silent);
        assert!(until(|| Connection::join(&address, "member", "").is_ok()));
    }

    #[test]
    fn trickled_hellos_do_not_keep_others_out() {
        let server = Server::start_on(Ipv4Addr::LOCALHOST, 0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let mut slow: Vec<TcpStream> = (0..UNSEATED_LIMIT).map(|_| TcpStream::connect(&address).unwrap()).collect();
        for stream in &mut slow {
            stream.write_all(&1000u32.to_le_bytes()).unwrap();
        }
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let trickle = std::thread::spawn(move || {
            while !stopping.load(Ordering::Relaxed) {
                for stream in &mut slow {
                    let _ = stream.write_all(&[0]);
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        });
        std::thread::sleep(PATIENCE + Duration::from_secs(1));
        let joined = Connection::join(&address, "member", "");
        stop.store(true, Ordering::Relaxed);
        trickle.join().unwrap();
        assert!(joined.is_ok(), "{:?}", joined.err());
    }

    #[test]
    fn the_inbox_is_capped_by_size() {
        let server = Server::start_on(Ipv4Addr::LOCALHOST, 0, "test", "", 4).unwrap();
        let address = format!("127.0.0.1:{}", server.port());
        let receiver = Connection::join(&address, "receiver", "").unwrap();
        let sender = Connection::join(&address, "sender", "").unwrap();
        let link = sender.link();
        for _ in 0..200 {
            link.send(receiver.mac(), vec![0; 60_000]);
        }
        link.send(receiver.mac(), b"last".to_vec());
        let inbox = &receiver.shared.inbox;
        assert!(until(|| inbox.lock().unwrap().back().is_some_and(|(_, body)| body == b"last")));
        let kept = inbox.lock().unwrap().iter().map(|(_, body)| body.len()).sum::<usize>();
        assert!(kept <= INBOX_LIMIT, "{kept}");
        assert!(kept > INBOX_LIMIT - 60_000);
    }
}
