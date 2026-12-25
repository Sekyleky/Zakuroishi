//! Download Play client discovery and sessions for titles that already have the game.
use serde::{Deserialize, Serialize};
use zakuro_common::result::{Level, Summary};
use crate::{kernel::ipc::{CommandBuffer, Descriptor, Header}, room::{Mac, BROADCAST}, services::{dlp::{self, Offer}, uds::Wireless}, System};

#[derive(Default, Serialize, Deserialize)]
pub struct Client {
    initialized: bool,
    scanning: bool,
    filter: u64,
    only: Mac,
    order: usize,
    found: Vec<(Mac, Offer, u64)>,
    pub(super) host: Option<Mac>,
    state: u32,
    node: u16,
    passphrase: Vec<u8>,
}

fn send(system: &System, to: Mac, message: Wireless) {
    if let (Some(room), Ok(bytes)) = (&system.room, postcard::to_allocvec(&message)) {
        room.send(to, bytes);
    }
}

pub(super) fn take(system: &mut System, from: Mac, message: &Wireless) -> bool {
    let c = &mut system.services.dlp_client;
    match message {
        Wireless::DlpOffer(offer) => {
            if c.scanning && (c.filter == 0 || c.filter == offer.child) && (c.only == [0; 6] || c.only == BROADCAST || c.only == from) {
                let now = system.cpu.cycles;
                if let Some(entry) = c.found.iter_mut().find(|entry| entry.0 == from) {
                    *entry = (from, offer.clone(), now);
                } else if c.found.len() < 16 {
                    c.found.push((from, offer.clone(), now));
                }
            }
            true
        }
        Wireless::DlpTaken { node_id } if c.host == Some(from) => {
            c.node = *node_id;
            c.state = 5;
            true
        }
        Wireless::DlpRefused if c.host == Some(from) => {
            c.host = None;
            c.node = 0;
            c.state = 1;
            true
        }
        Wireless::DlpStart if c.host == Some(from) => {
            c.state = 7;
            send(system, from, Wireless::DlpNeed { needs: false });
            true
        }
        Wireless::DlpBegin { passphrase } if c.host == Some(from) => {
            c.passphrase = passphrase.clone();
            c.state = 9;
            true
        }
        Wireless::DlpLeave if c.host == Some(from) => {
            c.host = None;
            c.node = 0;
            c.state = 1;
            true
        }
        _ => false,
    }
}

fn no_data(system: &mut System, buffer: &CommandBuffer, command: u16) {
    buffer.reply_error(&mut system.memory, command, dlp::result(1007, Summary::NotFound, Level::Status));
}

fn static_reply(system: &mut System, buffer: &CommandBuffer, command: u16, data: &[u8]) {
    let tls = system.kernel.current().map_or(0, |thread| thread.tls);
    let (destination, capacity) = buffer.static_buffer(&mut system.memory, tls, 0);
    let size = data.len().min(capacity as usize);
    system.memory.write_bytes(destination, &data[..size]);
    buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
    buffer.set(&mut system.memory, 1, 0);
    buffer.set(&mut system.memory, 2, Descriptor::static_buffer(size as u32, 0));
    buffer.set(&mut system.memory, 3, destination);
}

fn title_info(system: &System, mac: Mac, offer: &Offer) -> Vec<u8> {
    let mut out = vec![0u8; 0x13A8];
    out[..4].copy_from_slice(&((offer.child as u32) >> 8).to_le_bytes());
    out[8..14].copy_from_slice(&mac);
    let language = (system.config.language as usize).min(15);
    let at = 8 + language * 0x200;
    let at = if offer.smdh.get(at..at + 0x180).is_some_and(|s| s.iter().any(|&b| b != 0)) { at } else { 8 + 0x200 };
    if let Some(name) = offer.smdh.get(at..at + 0x180) {
        out[0x20..0x1A0].copy_from_slice(name);
    }
    if let Some(icon) = offer.smdh.get(0x24C0..0x36C0) {
        out[0x1A0..0x13A0].copy_from_slice(icon);
    }
    out
}

pub(super) fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    let command = header.command_id();
    // with wireless off what stays on the console still works, as it did
    // before there was a client here: setting up, taking down and asking
    // after its own state.
    let local = matches!(command, 0x0001..=0x0004 | 0x0006 | 0x000A | 0x000C | 0x0010 | 0x0011);
    if !local && system.room.as_ref().is_none_or(|room| !room.open()) {
        return false;
    }
    let word = |system: &mut System, i| buffer.get(&mut system.memory, i);
    match command {
        0x0001 | 0x0011 => {
            system.services.dlp_client = Client { initialized: true, state: 1, ..Client::default() };
            buffer.reply(&mut system.memory, command, &[]);
        }
        0x0002 => {
            leave(system);
            system.services.dlp_client = Client::default();
            buffer.reply(&mut system.memory, command, &[]);
        }
        0x0003 => buffer.reply(&mut system.memory, command, &[0; 7]),
        0x0004 => buffer.reply(&mut system.memory, command, &[0x0421]),
        0x0005 => {
            let filter = word(system, 2) as u64 | (word(system, 3) as u64) << 32;
            let mut mac = [0u8; 6];
            mac[..4].copy_from_slice(&word(system, 4).to_le_bytes());
            mac[4..].copy_from_slice(&word(system, 5).to_le_bytes()[..2]);
            let c = &mut system.services.dlp_client;
            c.filter = filter;
            c.only = mac;
            c.found.clear();
            c.order = 0;
            c.scanning = true;
            c.state = 2;
            buffer.reply(&mut system.memory, command, &[]);
        }
        0x0006 => {
            let c = &mut system.services.dlp_client;
            c.scanning = false;
            if c.state == 2 { c.state = 1; }
            buffer.reply(&mut system.memory, command, &[]);
        }
        0x0007 => {
            let mac = read_mac(system, buffer);
            let found = system.services.dlp_client.found.iter().find(|entry| entry.0 == mac);
            if let Some((_, offer, _)) = found {
                let mut info = vec![0u8; 0x298];
                info[..6].copy_from_slice(&mac);
                info[7] = 3;
                info[8] = offer.most;
                info[9] = offer.guests.saturating_add(1);
                info[0x294] = 6;
                static_reply(system, buffer, command, &info);
            } else { no_data(system, buffer, command); }
        }
        0x0008 | 0x0009 => {
            let mac = if command == 0x0008 { Some(read_mac(system, buffer)) } else { None };
            let reset = command == 0x0009 && word(system, 1) & 0xFF != 0;
            let now = system.cpu.cycles;
            let c = &mut system.services.dlp_client;
            c.found.retain(|entry| now.saturating_sub(entry.2) < crate::kernel::thread::nanos_to_ticks(5_000_000_000));
            if reset { c.order = 0; }
            let found = if let Some(mac) = mac {
                c.found.iter().find(|entry| entry.0 == mac)
            } else {
                c.found.get(c.order)
            }.map(|entry| (entry.0, entry.1.clone()));
            if let Some((mac, offer)) = found {
                if command == 0x0009 { c.order += 1; }
                let info = title_info(system, mac, &offer);
                static_reply(system, buffer, command, &info);
            } else { no_data(system, buffer, command); }
        }
        0x000A => {
            let mac = read_mac(system, buffer);
            system.services.dlp_client.found.retain(|entry| entry.0 != mac);
            buffer.reply(&mut system.memory, command, &[]);
        }
        0x000B => {
            let mac = read_mac(system, buffer);
            if !system.services.dlp_client.found.iter().any(|entry| entry.0 == mac) {
                no_data(system, buffer, command);
            } else {
                let node = crate::download_play::node(system.config.console_id, &system.config.username);
                let c = &mut system.services.dlp_client;
                c.scanning = false;
                c.host = Some(mac);
                c.state = 64;
                send(system, mac, Wireless::DlpJoin { node });
                buffer.reply(&mut system.memory, command, &[]);
            }
        }
        0x000C => {
            let c = &system.services.dlp_client;
            let status = (c.state << 24) | ((c.node != 0 && c.host.is_some()) as u32) << 16 | c.node as u32;
            buffer.reply(&mut system.memory, command, &[status, 0, 0, 0, 0]);
        }
        0x000D => {
            let room = word(system, 1) as usize & 0xFFFF;
            let node = system.services.dlp_client.node;
            let nodes = if node == 0 { vec![] } else { vec![1u16, node] };
            let tls = system.kernel.current().map_or(0, |thread| thread.tls);
            let (destination, capacity) = buffer.static_buffer(&mut system.memory, tls, 0);
            let data: Vec<u8> = nodes.iter().take(room).flat_map(|n| n.to_le_bytes()).collect();
            let size = data.len().min(capacity as usize);
            system.memory.write_bytes(destination, &data[..size]);
            buffer.set(&mut system.memory, 0, Header::new(command, 2, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, nodes.len() as u32);
            buffer.set(&mut system.memory, 3, Descriptor::static_buffer(size as u32, 0));
            buffer.set(&mut system.memory, 4, destination);
        }
        0x000E => {
            let id = word(system, 1) as u16;
            if id == system.services.dlp_client.node && id != 0 {
                let mut node = crate::download_play::node(system.config.console_id, &system.config.username);
                node[0x20..0x22].copy_from_slice(&id.to_le_bytes());
                let words: Vec<u32> = node.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect();
                buffer.reply(&mut system.memory, command, &words);
            } else { no_data(system, buffer, command); }
        }
        0x000F => {
            let mut bytes = [0u8; 12];
            let pass = &system.services.dlp_client.passphrase;
            let n = pass.len().min(9);
            bytes[..n].copy_from_slice(&pass[..n]);
            let words: Vec<u32> = bytes.chunks_exact(4).map(|w| u32::from_le_bytes(w.try_into().unwrap())).collect();
            buffer.reply(&mut system.memory, command, &words);
        }
        0x0010 => {
            leave(system);
            buffer.reply(&mut system.memory, command, &[]);
        }
        _ => return false,
    }
    true
}

fn read_mac(system: &mut System, buffer: &CommandBuffer) -> Mac {
    let a = buffer.get(&mut system.memory, 1).to_le_bytes();
    let b = buffer.get(&mut system.memory, 2).to_le_bytes();
    [a[0], a[1], a[2], a[3], b[0], b[1]]
}

fn leave(system: &mut System) {
    if let Some(host) = system.services.dlp_client.host.take() {
        send(system, host, Wireless::DlpLeave);
    }
    let c = &mut system.services.dlp_client;
    c.node = 0;
    c.state = 1;
    c.scanning = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{room::Link, services::{handle_request, tests::system_with_thread, Target}};

    #[test]
    fn scan_filters_offers_and_joins_the_matching_host() {
        let (mut system, buffer) = system_with_thread();
        let (local, remote) = Link::pair();
        let host = remote.mac();
        system.room = Some(local);
        let mut request = |command: u16, words: &[u32]| {
            buffer.set(&mut system.memory, 0, Header::new(command, words.len() as u32, 0).0);
            for (i, word) in words.iter().enumerate() {
                buffer.set(&mut system.memory, i as u32 + 1, *word);
            }
            handle_request(&mut system, Target::service("dlp:FKCL".into(), 0));
            buffer.get(&mut system.memory, 1)
        };
        assert_eq!(request(1, &[]), 0);
        assert_eq!(request(5, &[0, 0x30800, 0x40001, 0, 0, 0]), 0);
        let offer = Offer { child: 0x0004_0001_0003_0800, smdh: vec![], size: 10, guests: 0, most: 4, sends_child: true };
        let mut wrong = offer.clone();
        wrong.child += 1;
        take(&mut system, host, &Wireless::DlpOffer(wrong));
        assert!(system.services.dlp_client.found.is_empty());
        take(&mut system, host, &Wireless::DlpOffer(offer.clone()));
        assert_eq!(system.services.dlp_client.found.len(), 1);
        assert_eq!(&title_info(&system, host, &offer)[8..14], &host);
        buffer.set(&mut system.memory, 1, u32::from_le_bytes(host[..4].try_into().unwrap()));
        buffer.set(&mut system.memory, 2, u16::from_le_bytes(host[4..].try_into().unwrap()) as u32);
        assert_eq!(handle(&mut system, &buffer, Header::new(0x000B, 2, 0)), true);
        take(&mut system, host, &Wireless::DlpTaken { node_id: 2 });
        assert_eq!(system.services.dlp_client.node, 2);
        take(&mut system, host, &Wireless::DlpBegin { passphrase: b"123456789".to_vec() });
        assert_eq!(system.services.dlp_client.state, 9);
    }

    #[test]
    fn a_refusal_or_the_host_leaving_drops_host_and_node() {
        let (mut system, _) = system_with_thread();
        let (host, other) = ([1; 6], [2; 6]);
        for message in [Wireless::DlpRefused, Wireless::DlpLeave] {
            system.services.dlp_client = Client { initialized: true, host: Some(host), state: 5, node: 2, ..Client::default() };
            assert!(!take(&mut system, other, &message));
            assert_eq!(system.services.dlp_client.node, 2, "not our host");
            assert!(take(&mut system, host, &message));
            let c = &system.services.dlp_client;
            assert_eq!((c.host, c.node, c.state), (None, 0, 1));
        }
    }

    #[test]
    fn commands_on_the_console_itself_work_with_wireless_off() {
        let (mut system, buffer) = system_with_thread();
        let mut request = |command: u16| {
            buffer.set(&mut system.memory, 0, Header::new(command, 0, 0).0);
            handle_request(&mut system, Target::service("dlp:FKCL".into(), 0));
            buffer.get(&mut system.memory, 1)
        };
        for command in [0x0001, 0x0011, 0x0003, 0x0004, 0x0006, 0x000A, 0x000C, 0x0010, 0x0002] {
            assert_eq!(request(command), 0, "command {command:04X}");
        }
        for command in [0x0005, 0x0009, 0x000B] {
            assert_eq!(request(command), zakuro_common::result::errors::NOT_CONNECTED.0, "command {command:04X}");
        }
    }

    /// the client goes after everything else a state holds, so that the
    /// services are written as they were before it, and run-ahead rolls it
    /// back with them.
    #[test]
    fn the_client_is_kept_apart_from_the_services_older_states_hold() {
        let (mut system, _) = system_with_thread();
        let before = postcard::to_allocvec(&system.services).unwrap();
        system.services.dlp_client.node = 2;
        assert_eq!(postcard::to_allocvec(&system.services).unwrap(), before);

        let state = system.save_state().unwrap();
        system.services.dlp_client = Client::default();
        system.load_state(&state).unwrap();
        assert_eq!(system.services.dlp_client.node, 2);

        let mut system = System::new(crate::Config::default());
        system.services.dlp_client.node = 3;
        assert!(system.predict_frame().unwrap());
        system.services.dlp_client.node = 4;
        system.discard_prediction().unwrap();
        assert_eq!(system.services.dlp_client.node, 3);
    }
}
