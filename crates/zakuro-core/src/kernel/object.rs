use std::sync::Arc;

use zakuro_common::hash::IntMap;
use zakuro_common::VAddr;

use super::sync::{AddressArbiter, Event, Mutex, Semaphore, Timer};
use super::thread::ThreadId;

pub type Handle = u32;

pub const CURRENT_PROCESS: Handle = 0xFFFF_8001;
pub const CURRENT_THREAD: Handle = 0xFFFF_8000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct ObjectId(pub u32);

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub enum KObject {
    Thread(ThreadId),
    Event(Event),
    Mutex(Mutex),
    Semaphore(Semaphore),
    Timer(Timer),
    AddressArbiter(AddressArbiter),
    SharedMemory(SharedMemory),
    ClientSession(ClientSession),
    ClientPort(Arc<str>),
    Process,
    ResourceLimit,
}

impl KObject {
    pub fn type_name(&self) -> &'static str {
        match self {
            KObject::Thread(_) => "Thread",
            KObject::Event(_) => "Event",
            KObject::Mutex(_) => "Mutex",
            KObject::Semaphore(_) => "Semaphore",
            KObject::Timer(_) => "Timer",
            KObject::AddressArbiter(_) => "AddressArbiter",
            KObject::SharedMemory(_) => "SharedMemory",
            KObject::ClientSession(_) => "ClientSession",
            KObject::ClientPort(_) => "ClientPort",
            KObject::Process => "Process",
            KObject::ResourceLimit => "ResourceLimit",
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SharedMemory {
    pub name: String,
    pub address: VAddr,
    pub size: u32,
    pub paddr: u32,
    pub mapped_at: Option<VAddr>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ClientSession {
    pub service: Arc<str>,
    pub subhandle: u32,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
struct Slot {
    object: KObject,
    refcount: u32,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ObjectStore {
    slots: Vec<Option<Slot>>,
    free: Vec<u32>,
}

impl ObjectStore {
    pub fn insert(&mut self, object: KObject) -> ObjectId {
        let slot = Slot {
            object,
            refcount: 0,
        };
        if let Some(index) = self.free.pop() {
            self.slots[index as usize] = Some(slot);
            ObjectId(index)
        } else {
            self.slots.push(Some(slot));
            ObjectId(self.slots.len() as u32 - 1)
        }
    }

    pub fn get(&self, id: ObjectId) -> Option<&KObject> {
        self.slots
            .get(id.0 as usize)
            .and_then(|s| s.as_ref())
            .map(|s| &s.object)
    }

    pub fn get_mut(&mut self, id: ObjectId) -> Option<&mut KObject> {
        self.slots
            .get_mut(id.0 as usize)
            .and_then(|s| s.as_mut())
            .map(|s| &mut s.object)
    }

    pub(crate) fn add_ref(&mut self, id: ObjectId) {
        if let Some(Some(slot)) = self.slots.get_mut(id.0 as usize) {
            slot.refcount += 1;
        }
    }

    pub(crate) fn release(&mut self, id: ObjectId) {
        let Some(Some(slot)) = self.slots.get_mut(id.0 as usize) else {
            return;
        };
        slot.refcount = slot.refcount.saturating_sub(1);
        if slot.refcount == 0 {
            self.slots[id.0 as usize] = None;
            self.free.push(id.0);
        }
    }

    pub(crate) fn refcount(&self, id: ObjectId) -> u32 {
        self.slots.get(id.0 as usize).and_then(|s| s.as_ref()).map_or(0, |s| s.refcount)
    }

    pub fn iter(&self) -> impl Iterator<Item = (ObjectId, &KObject)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, s)| s.as_ref().map(|s| (ObjectId(i as u32), &s.object)))
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct HandleTable {
    entries: IntMap<Handle, ObjectId>,
    next: Handle,
    labels: IntMap<Handle, String>,
}

impl Default for HandleTable {
    fn default() -> Self {
        HandleTable {
            entries: IntMap::default(),
            next: 0x0001_0000,
            labels: IntMap::default(),
        }
    }
}

impl HandleTable {
    pub fn create(&mut self, store: &mut ObjectStore, id: ObjectId, label: &str) -> Handle {
        let handle = self.next;
        self.next += 1;
        self.entries.insert(handle, id);
        self.labels.insert(handle, label.to_owned());
        store.add_ref(id);
        handle
    }

    pub fn resolve(&self, handle: Handle) -> Option<ObjectId> {
        self.entries.get(&handle).copied()
    }

    pub fn duplicate_object(
        &mut self,
        store: &mut ObjectStore,
        id: ObjectId,
        label: &str,
    ) -> Handle {
        self.create(store, id, label)
    }

    pub fn close(&mut self, store: &mut ObjectStore, handle: Handle) -> bool {
        match self.entries.remove(&handle) {
            Some(id) => {
                self.labels.remove(&handle);
                store.release(id);
                true
            }
            None => false,
        }
    }

    pub fn label(&self, handle: Handle) -> &str {
        self.labels.get(&handle).map_or("?", |s| s.as_str())
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = (Handle, ObjectId)> + '_ {
        self.entries.iter().map(|(&h, &id)| (h, id))
    }
}

#[cfg(test)]
mod saved_name_tests {
    use super::*;

    #[derive(serde::Serialize)]
    #[allow(dead_code)]
    enum Old {
        Thread,
        Event,
        Mutex,
        Semaphore,
        Timer,
        AddressArbiter,
        SharedMemory,
        ClientSession { service: String, subhandle: u32 },
        ClientPort(String),
    }

    #[test]
    fn names_saved_as_strings_load_and_save_the_same() {
        for name in ["", "gsp::Gpu", "srv:", "pört\u{FFFD}"] {
            let session = Old::ClientSession { service: name.into(), subhandle: 0x1234_5678 };
            for old in [session, Old::ClientPort(name.into())] {
                let bytes = postcard::to_allocvec(&old).unwrap();
                let new: KObject = postcard::from_bytes(&bytes).unwrap();
                match &new {
                    KObject::ClientSession(s) => assert_eq!((&*s.service, s.subhandle), (name, 0x1234_5678)),
                    KObject::ClientPort(port) => assert_eq!(&**port, name),
                    other => panic!("loaded as {other:?}"),
                }
                assert_eq!(postcard::to_allocvec(&new).unwrap(), bytes);
            }
        }
    }
}
