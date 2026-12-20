//! Local wireless is not part of this build: Zakuroishi's own engine has the
//! rooms. These are only the types the rest of the engine names, so that its
//! files stay as upstream has them. Nothing here reaches a network.

use std::net::{IpAddr, SocketAddr};

pub type Mac = [u8; 6];
pub const DEFAULT_PORT: u16 = 24880;

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub mac: Option<Mac>,
    pub port: u16,
    pub name: String,
    pub game: String,
    pub blocked: Vec<Mac>,
    pub title: u64,
    pub room: Option<Room>,
}

impl Settings {
    pub fn parse_peers(&mut self, _peers: &str) {}
}

#[derive(Debug, Clone)]
pub enum Room {
    Host { port: u16, password: String },
    Join { address: String, password: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub mac: Mac,
    pub name: String,
    pub game: String,
    pub address: SocketAddr,
    pub bars: u8,
}

pub fn mac_string(mac: &Mac) -> String {
    mac.map(|byte| format!("{byte:02X}")).join(":")
}

pub fn parse_mac(text: &str) -> Option<Mac> {
    let bytes: Option<Vec<u8>> = text.split(':').map(|byte| u8::from_str_radix(byte, 16).ok()).collect();
    bytes?.try_into().ok()
}

/// Every console the same one: no other ever hears from it.
pub fn new_mac() -> Mac {
    [0x40, 0xF4, 0x07, 0, 0, 1]
}

pub fn set_tailnet(_addresses: Vec<IpAddr>) {}
