//! nwm::UDS with the console's wireless switched off, see wireless: every
//! request goes on to the answer services::offline gives.

use serde::{Deserialize, Serialize};

use crate::kernel::ipc::{CommandBuffer, Header};
use crate::wireless::{Found, Mac, Settings};
use crate::System;

#[derive(Default, Serialize, Deserialize)]
pub struct UdsState {}

impl UdsState {
    pub(crate) fn take_host(&mut self, _before: &mut UdsState) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Activity {
    Off,
    Idle,
    Searching,
    Hosting(u8),
    Connected(u8),
}

pub struct Invite {
    pub name: String,
    pub game: String,
}

pub fn handle(_system: &mut System, _buffer: &CommandBuffer, _header: Header) -> bool {
    false
}

pub fn tick(_system: &mut System) {}
pub fn listen(_system: &mut System) {}
pub fn configure(_system: &mut System, _settings: Option<Settings>) {}
pub fn invite(_system: &mut System, _mac: Mac) {}
pub fn kick(_system: &mut System, _mac: Mac) {}

pub fn activity(_system: &System) -> Activity {
    Activity::Off
}

pub fn found(_system: &System) -> Vec<Found> {
    Vec::new()
}

pub fn room(_system: &System) -> Vec<Mac> {
    Vec::new()
}

pub fn room_status(_system: &System) -> Option<String> {
    None
}

pub fn invites(_system: &mut System) -> Vec<Invite> {
    Vec::new()
}
