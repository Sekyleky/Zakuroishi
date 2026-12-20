//! Download Play with the console's wireless switched off, see wireless.

use serde::{Deserialize, Serialize};

use crate::kernel::ipc::{CommandBuffer, Descriptor, Header};
use crate::wireless::Mac;
use crate::System;

#[derive(Default, Serialize, Deserialize)]
pub struct DlpState {
    pub smdh: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Session {
    pub host: Mac,
    pub child: u64,
    pub title: String,
    pub player: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Download {
    Searching,
    Joining,
    Joined,
    Begun([u8; 16]),
    Lost,
}

pub fn handle(_system: &mut System, _buffer: &CommandBuffer, _header: Header, _name: &str) -> bool {
    false
}

pub fn tick(_system: &mut System) {}
pub fn search(_system: &mut System) {}
pub fn join(_system: &mut System, _host: Mac) {}

pub fn busy(_system: &System) -> bool {
    false
}

pub fn sessions(_system: &System) -> Vec<Session> {
    Vec::new()
}

pub fn download(_system: &System) -> Download {
    Download::Searching
}

/// Success, the words, and data in the caller's first static buffer, whose
/// descriptor and address are 0x100 bytes into its command buffer.
pub(crate) fn reply_static(system: &mut System, buffer: &CommandBuffer, command: u16, words: &[u32], data: &[u8]) {
    let room = (buffer.get(&mut system.memory, 0x40) >> 14) as usize;
    let address = buffer.get(&mut system.memory, 0x41);
    let data = &data[..data.len().min(room)];
    system.memory.write_bytes(address, data);
    let count = words.len() as u32 + 1;
    buffer.set(&mut system.memory, 0, Header::new(command, count, 2).0);
    buffer.set(&mut system.memory, 1, 0);
    for (index, &word) in words.iter().enumerate() {
        buffer.set(&mut system.memory, index as u32 + 2, word);
    }
    buffer.set(&mut system.memory, count + 1, Descriptor::static_buffer(data.len() as u32, 0));
    buffer.set(&mut system.memory, count + 2, address);
}
