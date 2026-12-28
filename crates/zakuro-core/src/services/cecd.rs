use crate::kernel::ipc::{CommandBuffer, Descriptor, Header};
use crate::kernel::object::{KObject, ObjectId};
use crate::kernel::sync::ResetType;
use crate::System;

const WORKING: u32 = 0;
const IDLE: u32 = 1;

#[derive(serde::Serialize, serde::Deserialize)]
pub struct CecdState {
    state: u32,
    events: Option<[ObjectId; 2]>,
}

impl Default for CecdState {
    fn default() -> Self {
        CecdState { state: IDLE, events: None }
    }
}

pub fn handle(system: &mut System, buffer: &CommandBuffer, header: Header) -> bool {
    let command = header.command_id();
    let reply = |system: &mut System, values: &[u32]| buffer.reply(&mut system.memory, command, values);
    match command {
        0x000B | 0x000C => {
            system.services.cecd.state = if command == 0x000B { WORKING } else { IDLE };
            let changed = events(system)[1];
            system.kernel.signal_event(changed);
            reply(system, &[]);
        }
        0x000E => {
            let state = system.services.cecd.state;
            reply(system, &[state]);
        }
        0x000F | 0x0010 => {
            let object = events(system)[command as usize - 0x000F];
            let handle = system.kernel.handles.create(&mut system.kernel.objects, object, "cecd:u event");
            buffer.set(&mut system.memory, 0, Header::new(command, 1, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, Descriptor::handles(1));
            buffer.set(&mut system.memory, 3, handle);
        }
        0x0012 => reply(system, &[0]),
        _ => return false,
    }
    true
}

fn events(system: &mut System) -> [ObjectId; 2] {
    if let Some(events) = system.services.cecd.events {
        return events;
    }
    let events = ["cecd:u:InfoEvent", "cecd:u:ChangeStateEvent"].map(|name| {
        let object = system.kernel.objects.insert(KObject::Event(crate::kernel::sync::Event::new(ResetType::OneShot, name)));
        system.kernel.objects.add_ref(object);
        object
    });
    system.services.cecd.events = Some(events);
    events
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::tests::system_with_thread;
    use crate::services::{handle_request, Target};

    #[test]
    fn the_inbox_reads_empty_offline() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x0012, 4, 0).0);
        buffer.set(&mut system.memory, 1, 0x0000_0060);
        buffer.set(&mut system.memory, 2, 0x000E_C300);
        buffer.set(&mut system.memory, 3, 2);
        buffer.set(&mut system.memory, 4, 0x0000_1012);

        handle_request(&mut system, Target::service("cecd:u".into(), 0));

        assert_eq!(buffer.header(&mut system.memory), Header::new(0x0012, 2, 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        assert_eq!(buffer.get(&mut system.memory, 2), 0);
        assert!(system.services.unimplemented.is_empty());
    }
}
