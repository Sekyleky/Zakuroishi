//! No Download Play in this build, see zakuro_core::wireless.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::mpsc::{channel, Receiver};

use zakuro_core::folders::Folders;
use zakuro_core::System;

pub enum Fetched {
    Size(u64),
    Progress(u64, u64),
    Done,
    Failed(&'static str),
}

pub struct Child;

impl Child {
    pub fn of(_folders: &Folders, _recompiled: &Path, _id: u64) -> Child {
        Child
    }

    pub fn built(&self) -> bool {
        false
    }
}

#[derive(Default)]
pub struct Host;

impl Host {
    pub fn update(&mut self, _system: &System, _folders: &Folders) {}
}

pub fn fetch(_address: SocketAddr, _id: u64, _child: Child, _download: bool) -> Receiver<Fetched> {
    let (said, receiver) = channel();
    let _ = said.send(Fetched::Failed("Not in this build"));
    receiver
}

pub fn forget(_child: &Child) {}
pub fn sweep(_folders: &Folders, _recompiled: &Path) {}
pub fn ended(_folders: &Folders, _id: u64, _data: &Path, _recompiled: &Path) {}
