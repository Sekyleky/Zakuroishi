use serde::{Deserialize, Serialize};

pub mod ac;
pub mod apt;
pub mod boss;
pub mod cam;
pub mod cecd;
pub mod err;
pub mod cfg;
pub mod dsp;
pub mod dsp_aac;
pub mod dsp_mixer;
pub mod dsp_voices;
pub mod frd;
pub mod fs;
pub mod glyphs;
pub mod gsp;
pub mod hid;
pub mod ir;
pub mod ir_rst;
pub mod keyboard;
pub mod ldr_ro;
pub mod mic;
pub mod mii_selector;
pub mod misc;
pub mod nfc;
pub mod shared_font;
pub mod host_archive;
pub mod soc;
pub mod srv;
pub mod system_archives;
pub mod dlp;
pub mod uds;
pub mod uds_frames;
pub mod y2r;

use std::collections::BTreeMap;

use crate::kernel::ipc::{CommandBuffer, Header};
use crate::System;

#[derive(Debug, Clone)]
pub enum Target {
    Port(String),
    Service { name: String, subhandle: u32 },
}

impl Target {
    pub fn port(name: String) -> Target {
        Target::Port(name)
    }

    pub fn service(name: String, subhandle: u32) -> Target {
        Target::Service { name, subhandle }
    }

    pub fn name(&self) -> &str {
        match self {
            Target::Port(name) => name,
            Target::Service { name, .. } => name,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
pub struct ServiceState {
    pub srv: srv::SrvState,
    pub apt: apt::AptState,
    pub gsp: gsp::GspState,
    pub hid: hid::HidState,
    pub fs: fs::FsState,
    pub dsp: dsp::DspState,
    pub ir: ir::IrState,
    pub ir_rst: ir_rst::IrRstState,
    pub mic: mic::MicState,
    pub y2r: y2r::Y2rState,
    pub nfc: nfc::NfcState,
    pub cecd: cecd::CecdState,
    pub boss: boss::BossState,
    pub cam: cam::CamState,
    pub uds: uds::UdsState,
    pub dlp: dlp::DlpState,
    #[serde(default)]
    pub ac: ac::AcState,
    #[serde(default)]
    pub frd: frd::FrdState,
    #[serde(skip)]
    pub soc: soc::SocState,
    #[serde(with = "zakuro_common::serial::pairs")]
    pub unimplemented: BTreeMap<(String, u16), u32>,
}

impl ServiceState {
    pub(crate) fn take_host(&mut self, before: &mut ServiceState) {
        self.fs.user_dir = std::mem::take(&mut before.fs.user_dir);
        self.fs.mods = before.fs.mods.take();
        self.dsp.take_host(&mut before.dsp);
        self.uds.take_host(&mut before.uds);
        self.soc.take_host(&mut before.soc);
    }
}

pub fn handle_request(system: &mut System, target: Target) {
    let Some(thread) = system.kernel.current() else {
        return;
    };
    let buffer = CommandBuffer::new(thread.tls);
    let header = buffer.header(&mut system.memory);
    let command = header.command_id();
    let name = target.name().to_owned();

    log::trace!(
        "IPC {name} cmd 0x{command:04X} ({} normal, {} translate)",
        header.normal_params(),
        header.translate_params()
    );

    let handled = match name.as_str() {
        "srv:" | "srv:pm" => srv::handle(system, &buffer, header),
        "APT:U" | "APT:A" | "APT:S" => apt::handle(system, &buffer, header),
        "gsp::Gpu" => gsp::handle(system, &buffer, header),
        "hid:USER" | "hid:SPVR" => hid::handle(system, &buffer, header),
        "fs:USER" | "FSFile" | "FSDirectory" => fs::handle(system, &buffer, header, &target),
        "cfg:u" | "cfg:s" | "cfg:i" => cfg::handle(system, &buffer, header),
        "err:f" => err::handle(system, &buffer, header),
        "dsp::DSP" => dsp::handle(system, &buffer, header),
        "ldr:ro" => ldr_ro::handle(system, &buffer, header),
        "ir:USER" => ir::handle(system, &buffer, header),
        "ir:rst" => ir_rst::handle(system, &buffer, header),
        "mic:u" => mic::handle(system, &buffer, header),
        "y2r:u" => y2r::handle(system, &buffer, header),
        "frd:u" | "frd:a" => frd::handle(system, &buffer, header),
        "nfc:u" | "nfc:m" => nfc::handle(system, &buffer, header),
        "cecd:u" | "cecd:s" => cecd::handle(system, &buffer, header),
        "boss:U" | "boss:P" => boss::handle(system, &buffer, header),
        "cam:u" => cam::handle(system, &buffer, header),
        "nwm::UDS" => uds::handle(system, &buffer, header),
        "ac:u" | "ac:i" => ac::handle(system, &buffer, header),
        "soc:U" => soc::handle(system, &buffer, header),
        "dlp:SRVR" | "dlp:FKCL" => dlp::handle(system, &buffer, header, &name),
        _ => misc::handle(system, &buffer, header, &name),
    };

    if !handled {
        if name == "ssl:C" && header.command_id() == 0x0001 {
            buffer.reply(&mut system.memory, 0x0001, &[]);
        } else if name == "ssl:C" && header.command_id() == 0x0011 {
            let size = buffer.get(&mut system.memory, 1) as usize;
            let (descriptor, addr) = (buffer.get(&mut system.memory, 2), buffer.get(&mut system.memory, 3));
            let pinned = std::env::var("ZAKURO_CLOCK").ok().and_then(|clock| clock.parse::<u64>().ok());
            let mut state = pinned.unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64)) | 1;
            let random: Vec<u8> = (0..size)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    state as u8
                })
                .collect();
            system.memory.write_bytes(addr, &random);
            buffer.set(&mut system.memory, 0, Header::new(0x0011, 1, 2).0);
            buffer.set(&mut system.memory, 1, 0);
            buffer.set(&mut system.memory, 2, descriptor);
            buffer.set(&mut system.memory, 3, addr);
        } else if is_network_service(&name) {
            offline(system, &buffer, header, &name);
        } else {
            unimplemented(system, &buffer, header, &name);
        }
    }
}

fn is_network_service(name: &str) -> bool {
    matches!(
        name,
        "frd:u" | "frd:a"
            | "nwm::UDS"
            | "dlp:SRVR" | "dlp:FKCL"
            | "http:C"
            | "ssl:C"
            | "nim:aoc" | "nim:s" | "nim:u"
            | "ac:u" | "ac:i"
            | "olv:u"
            | "act:u" | "act:a"
    )
}

fn offline(system: &mut System, buffer: &CommandBuffer, header: Header, service: &str) {
    use zakuro_common::result::errors;
    let command = header.command_id();
    let (name, code) = match service {
        "nwm::UDS" | "dlp:SRVR" | "dlp:FKCL" => ("WIRELESS_OFF", errors::UDS_WIRELESS_OFF),
        _ => ("NOT_CONNECTED", errors::NOT_CONNECTED),
    };
    let count = system
        .services
        .unimplemented
        .entry((service.to_owned(), command))
        .or_insert(0);
    *count += 1;
    if *count == 1 {
        log::warn!(
            "network service {service} command 0x{command:04X}: no network, replying \
             {name} ({code}) instead of stubbing success"
        );
    }
    buffer.reply_error(&mut system.memory, command, code.0);
}

pub fn unimplemented(system: &mut System, buffer: &CommandBuffer, header: Header, service: &str) {
    let command = header.command_id();
    let count = system
        .services
        .unimplemented
        .entry((service.to_owned(), command))
        .or_insert(0);
    *count += 1;
    if *count == 1 {
        let mut args = Vec::new();
        for i in 1..=header.normal_params().min(8) {
            args.push(format!("0x{:08X}", buffer.get(&mut system.memory, i)));
        }
        log::warn!(
            "unimplemented {service} command 0x{command:04X}({})",
            args.join(", ")
        );
    }
    buffer.reply(&mut system.memory, command, &[]);
    for index in 2..8 {
        buffer.set(&mut system.memory, index, 0);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Config;

    #[test]
    fn a_library_applet_is_there_only_once_prepared() {
        let (mut system, buffer) = system_with_thread();
        let is_registered = |system: &mut System, applet: u32| {
            buffer.set(&mut system.memory, 0, Header::new(0x0009, 1, 0).0);
            buffer.set(&mut system.memory, 1, applet);
            handle_request(system, Target::service("APT:A".into(), 0));
            assert_eq!(buffer.get(&mut system.memory, 1), 0);
            buffer.get(&mut system.memory, 2)
        };
        assert_eq!(is_registered(&mut system, 0x400), 0);
        assert_eq!(is_registered(&mut system, 0x402), 0);
        assert_eq!(is_registered(&mut system, 0x101), 1);
        buffer.set(&mut system.memory, 0, Header::new(0x0018, 1, 0).0);
        buffer.set(&mut system.memory, 1, 0x401);
        handle_request(&mut system, Target::service("APT:A".into(), 0));
        assert_eq!(is_registered(&mut system, 0x400), 1);
        assert_eq!(is_registered(&mut system, 0x401), 1);
        assert_eq!(is_registered(&mut system, 0x402), 0);
    }

    pub(crate) fn system_with_thread() -> (System, CommandBuffer) {
        let mut system = System::new(Config::default());
        let id = system
            .kernel
            .create_thread("main", 0x0010_0000, 0x1000_0000, 0, 0x30, 0);
        system.map_tls_page(id);
        system.kernel.current_thread = Some(id);
        let buffer = CommandBuffer::new(system.kernel.thread(id).tls);
        (system, buffer)
    }

    #[test]
    fn local_wireless_reports_wireless_off() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x001B, 12, 2).0);
        assert_eq!(buffer.get(&mut system.memory, 0), 0x001B_0302);

        handle_request(&mut system, Target::service("nwm::UDS".into(), 0));

        assert_eq!(buffer.header(&mut system.memory), Header::new(0x001B, 1, 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0xC941_1002);
    }

    #[test]
    fn other_network_services_report_not_connected() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x0003, 0, 2).0);

        handle_request(&mut system, Target::service("frd:u".into(), 0));

        assert_eq!(
            buffer.get(&mut system.memory, 1),
            zakuro_common::result::errors::NOT_CONNECTED.0
        );
    }

    #[test]
    fn friends_answer_offline() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x0011, 2, 0).0);
        buffer.set(&mut system.memory, 2, 20);

        handle_request(&mut system, Target::service("frd:u".into(), 0));

        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        assert_eq!(buffer.get(&mut system.memory, 2), 0);
    }

    #[test]
    fn local_friend_codes_are_strangers() {
        use crate::kernel::ipc::Descriptor;
        let (mut system, buffer) = system_with_thread();
        let tls = system.kernel.current().unwrap().tls;
        buffer.set(&mut system.memory, 0x40, Descriptor::static_buffer(16, 0));
        buffer.set(&mut system.memory, 0x41, tls + 0x400);
        system.memory.write_bytes(tls + 0x400, &[0xFF; 16]);
        buffer.set(&mut system.memory, 0, Header::new(0x001C, 1, 2).0);
        buffer.set(&mut system.memory, 1, 2);

        handle_request(&mut system, Target::service("frd:u".into(), 0));

        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        assert_eq!(buffer.get(&mut system.memory, 2), Descriptor::static_buffer(16, 0));
        let mut codes = [0xFFu8; 16];
        system.memory.read_bytes(tls + 0x400, &mut codes);
        assert_eq!(codes, [0; 16]);
    }

    #[test]
    fn my_mii_is_the_consoles() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x000A, 0, 0).0);

        handle_request(&mut system, Target::service("frd:u".into(), 0));

        assert_eq!(buffer.header(&mut system.memory), Header::new(0x000A, 25, 0));
        let mii: Vec<u8> = (2..26).flat_map(|i| buffer.get(&mut system.memory, i).to_le_bytes()).collect();
        assert_eq!(mii, super::mii_selector::console_mii(&system.config.user_name));
    }

    #[test]
    fn infrared_events_are_real_handles() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x000C, 0, 0).0);

        handle_request(&mut system, Target::service("ir:USER".into(), 0));

        assert_eq!(buffer.header(&mut system.memory), Header::new(0x000C, 1, 2));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        let handle = buffer.get(&mut system.memory, 3);
        assert!(system.kernel.resolve(handle).is_some());
        assert!(system.services.unimplemented.is_empty());
    }

    #[test]
    fn streetpass_stops_and_says_so() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x0010, 0, 0).0);
        handle_request(&mut system, Target::service("cecd:u".into(), 0));
        let handle = buffer.get(&mut system.memory, 3);
        let object = system.kernel.resolve(handle).expect("a real event");

        buffer.set(&mut system.memory, 0, Header::new(0x000C, 1, 0).0);
        buffer.set(&mut system.memory, 1, 0xB);
        handle_request(&mut system, Target::service("cecd:u".into(), 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        let signaled = match system.kernel.objects.get(object) {
            Some(crate::kernel::object::KObject::Event(event)) => event.signaled,
            _ => false,
        };
        assert!(signaled);
        assert!(system.services.unimplemented.is_empty());
    }

    #[test]
    fn cameras_see_black() {
        use zakuro_cpu::Bus;
        let (mut system, buffer) = system_with_thread();
        let destination = buffer.address() + 0x400;
        buffer.set(&mut system.memory, 0, Header::new(0x0007, 4, 2).0);
        for (index, value) in [(1, destination), (2, 1), (3, 16), (4, 16)] {
            buffer.set(&mut system.memory, index, value);
        }
        handle_request(&mut system, Target::service("cam:u".into(), 0));
        assert_eq!(buffer.header(&mut system.memory), Header::new(0x0007, 1, 2));
        let object = system.kernel.resolve(buffer.get(&mut system.memory, 3)).expect("a real event");

        buffer.set(&mut system.memory, 0, Header::new(0x0001, 1, 0).0);
        buffer.set(&mut system.memory, 1, 1);
        handle_request(&mut system, Target::service("cam:u".into(), 0));
        cam::frame(&mut system);

        let signaled = match system.kernel.objects.get(object) {
            Some(crate::kernel::object::KObject::Event(event)) => event.signaled,
            _ => false,
        };
        assert!(signaled);
        assert_eq!(system.memory.read32(destination), 0x8010_8010);
        assert!(system.services.unimplemented.is_empty());
    }

    #[test]
    fn sleep_query_replies_are_acknowledged() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x003E, 2, 0).0);
        buffer.set(&mut system.memory, 1, 0x300);
        buffer.set(&mut system.memory, 2, 0);

        handle_request(&mut system, Target::service("APT:A".into(), 0));

        assert_eq!(buffer.header(&mut system.memory), Header::new(0x003E, 1, 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        assert!(system.services.unimplemented.is_empty());
    }

    #[test]
    fn library_applets_answer_and_close() {
        use crate::kernel::ipc::Descriptor;
        use zakuro_common::memory_map::TLS_IPC_STATIC_BUFFERS;

        let (mut system, buffer) = system_with_thread();
        let tls = system.kernel.current().unwrap().tls;
        let page = tls & !0xFFF;
        let apt = || Target::service("APT:A".into(), 0);
        let word = |value: u32| value.to_le_bytes();

        system.memory.write_bytes(tls + TLS_IPC_STATIC_BUFFERS, &word(Descriptor::static_buffer(0x100, 0)));
        system.memory.write_bytes(tls + TLS_IPC_STATIC_BUFFERS + 4, &word(page + 0xC00));
        let receive = |system: &mut System| {
            buffer.set(&mut system.memory, 0, Header::new(0x000D, 2, 0).0);
            buffer.set(&mut system.memory, 1, 0x300);
            buffer.set(&mut system.memory, 2, 0x100);
            handle_request(system, Target::service("APT:A".into(), 0));
            (1..=4).chain([6]).map(|i| buffer.get(&mut system.memory, i)).collect::<Vec<_>>()
        };

        buffer.set(&mut system.memory, 0, Header::new(0x0002, 2, 0).0);
        buffer.set(&mut system.memory, 1, 0x300);
        handle_request(&mut system, apt());
        assert_eq!(receive(&mut system)[..3], [0, 0, 1]);

        buffer.set(&mut system.memory, 0, Header::new(0x0018, 1, 0).0);
        buffer.set(&mut system.memory, 1, 0x406);
        handle_request(&mut system, apt());

        system.memory.write_bytes(page + 0x800, &word(0x11_8000));
        buffer.set(&mut system.memory, 0, Header::new(0x000C, 4, 4).0);
        for (i, value) in [0x300, 0x406, 2, 0x20, 0, 0, Descriptor::static_buffer(0x20, 0), page + 0x800]
            .into_iter()
            .enumerate()
        {
            buffer.set(&mut system.memory, i as u32 + 1, value);
        }
        handle_request(&mut system, apt());
        buffer.set(&mut system.memory, 0, Header::new(0x000E, 2, 0).0);
        handle_request(&mut system, apt());
        let glanced = buffer.get(&mut system.memory, 6);
        assert!(system.kernel.handles.close(&mut system.kernel.objects, glanced));
        let response = receive(&mut system);
        assert_eq!(response[..3], [0, 0x406, 3], "the applet answers the request");
        let block = system.kernel.resolve(response[4]).and_then(|object| system.kernel.objects.get(object));
        assert!(
            matches!(block, Some(crate::kernel::object::KObject::SharedMemory(_))),
            "with a block for the capture"
        );

        buffer.set(&mut system.memory, 0, Header::new(0x001E, 2, 4).0);
        for (i, value) in [0x406, 0x40, 0, 0, Descriptor::static_buffer(0x40, 0), page + 0x800]
            .into_iter()
            .enumerate()
        {
            buffer.set(&mut system.memory, i as u32 + 1, value);
        }
        handle_request(&mut system, apt());
        assert_eq!(receive(&mut system)[..4], [0, 0x406, 10, 0x40], "and closes, handing back a result");
        assert!(system.services.unimplemented.is_empty());
    }

    #[test]
    fn the_mii_selector_picks_the_consoles_mii() {
        use crate::kernel::ipc::Descriptor;
        use zakuro_common::memory_map::TLS_IPC_STATIC_BUFFERS;

        let (mut system, buffer) = system_with_thread();
        let tls = system.kernel.current().unwrap().tls;
        let page = tls & !0xFFF;
        let apt = || Target::service("APT:U".into(), 0);
        let word = |value: u32| value.to_le_bytes();
        system.memory.write_bytes(tls + TLS_IPC_STATIC_BUFFERS, &word(Descriptor::static_buffer(0x100, 0)));
        system.memory.write_bytes(tls + TLS_IPC_STATIC_BUFFERS + 4, &word(page + 0xC00));

        buffer.set(&mut system.memory, 0, Header::new(0x001E, 2, 4).0);
        for (i, value) in [0x402, 0x104, 0, 0, Descriptor::static_buffer(0x104, 0), page + 0x800]
            .into_iter()
            .enumerate()
        {
            buffer.set(&mut system.memory, i as u32 + 1, value);
        }
        handle_request(&mut system, apt());

        buffer.set(&mut system.memory, 0, Header::new(0x000D, 2, 0).0);
        buffer.set(&mut system.memory, 1, 0x300);
        buffer.set(&mut system.memory, 2, 0x100);
        handle_request(&mut system, apt());
        let reply: Vec<u32> = (1..=4).map(|i| buffer.get(&mut system.memory, i)).collect();
        assert_eq!(reply, [0, 0x402, 10, 0x84]);
        let mut answer = vec![0; 0x84];
        system.memory.read_bytes(page + 0xC00, &mut answer);
        assert_eq!(answer, mii_selector::result("Zakuro"));
    }
}
