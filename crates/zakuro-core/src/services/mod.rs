pub mod apt;
pub mod boss;
pub mod cam;
pub mod cecd;
pub mod err;
pub mod cfg;
pub mod dlp;
mod dlp_client;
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
pub mod srv;
pub mod system_archives;
pub mod uds;
pub mod y2r;

use std::collections::BTreeMap;

use std::sync::Arc;

use crate::kernel::ipc::{CommandBuffer, Header};
use crate::System;

#[derive(Debug, Clone)]
pub enum Target {
    Port(Arc<str>),
    Service { name: Arc<str>, subhandle: u32 },
}

impl Target {
    pub fn port(name: Arc<str>) -> Target {
        Target::Port(name)
    }

    pub fn service(name: Arc<str>, subhandle: u32) -> Target {
        Target::Service { name, subhandle }
    }

    pub fn name(&self) -> &str {
        match self {
            Target::Port(name) => name,
            Target::Service { name, .. } => name,
        }
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct ServiceState {
    pub srv: srv::SrvState,
    pub apt: apt::AptState,
    pub gsp: gsp::GspState,
    pub hid: hid::HidState,
    pub fs: fs::FsState,
    pub dsp: dsp::DspState,
    pub ir: ir::IrState,
    pub ir_rst: ir_rst::IrRstState,
    pub y2r: y2r::Y2rState,
    pub nfc: nfc::NfcState,
    pub cecd: cecd::CecdState,
    pub boss: boss::BossState,
    pub cam: cam::CamState,
    pub mic: mic::MicState,
    pub uds: uds::UdsState,
    pub dlp: dlp::DlpState,
    #[serde(skip)]
    pub dlp_client: dlp_client::Client,
    pub unimplemented: BTreeMap<(String, u16), u32>,
}

pub fn handle_request(system: &mut System, target: Target) {
    let Some(thread) = system.kernel.current() else {
        return;
    };
    let buffer = CommandBuffer::new(thread.tls);
    let header = buffer.header(&mut system.memory);
    let command = header.command_id();
    let name = target.name();

    if system.speculating() && !speculation_safe(name, command) {
        system.abort_speculation();
        return;
    }

    log::trace!(
        "IPC {name} cmd 0x{command:04X} ({} normal, {} translate)",
        header.normal_params(),
        header.translate_params()
    );

    let handled = match name {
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
        "y2r:u" => y2r::handle(system, &buffer, header),
        "frd:u" | "frd:a" => frd::handle(system, &buffer, header),
        "nfc:u" | "nfc:m" => nfc::handle(system, &buffer, header),
        "cecd:u" | "cecd:s" => cecd::handle(system, &buffer, header),
        "boss:U" | "boss:P" => boss::handle(system, &buffer, header),
        "cam:u" | "cam:s" => cam::handle(system, &buffer, header),
        "mic:u" => mic::handle(system, &buffer, header),
        "nwm::UDS" => uds::handle(system, &buffer, header),
        "dlp:SRVR" => dlp::handle(system, &buffer, header),
        "dlp:FKCL" => dlp_client::handle(system, &buffer, header),
        _ => misc::handle(system, &buffer, header, name),
    };

    if !handled {
        if is_network_service(name) {
            offline(system, &buffer, header, name);
        } else {
            unimplemented(system, &buffer, header, name);
        }
    }
}

fn speculation_safe(name: &str, command: u16) -> bool {
    match name {
        "srv:" | "srv:pm" | "gsp::Gpu" | "hid:USER" | "hid:SPVR" | "dsp::DSP"
        | "cfg:u" | "cfg:s" | "cfg:i" | "y2r:u" => true,
        "APT:U" | "APT:A" | "APT:S" => matches!(command,
            0x0005 | 0x0006 | 0x0009 | 0x000B | 0x000D | 0x000E | 0x0043 |
            0x0050 | 0x0056 | 0x0058 | 0x0101..=0x0103),
        "FSFile" => matches!(command, 0x0802 | 0x0804 | 0x0806 | 0x080B | 0x080C),
        "FSDirectory" => matches!(command, 0x0801 | 0x0802),
        _ => false,
    }
}

fn is_network_service(name: &str) -> bool {
    matches!(
        name,
        "frd:u" | "frd:a"
            | "nwm::UDS"
            | "dlp:SRVR"
            | "dlp:FKCL"
            | "http:C"
            | "ssl:C"
            | "nim:aoc" | "nim:s" | "nim:u"
            | "ac:u" | "ac:i"
            | "olv:u"
            | "act:u" | "act:a"
    )
}

pub(crate) fn qa_trace(category: &str, command: u16) -> bool {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    static WINDOWS: Mutex<BTreeMap<(String, u16), (Instant, u32)>> = Mutex::new(BTreeMap::new());
    if option_env!("ZAKURO_QA_TRACE").is_none() {
        return false;
    }
    let mut windows = WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    let window = windows.entry((category.to_owned(), command)).or_insert((Instant::now(), 0));
    if window.0.elapsed() >= Duration::from_secs(1) {
        *window = (Instant::now(), 0);
    }
    window.1 += 1;
    window.1 <= 16
}

fn offline(system: &mut System, buffer: &CommandBuffer, header: Header, service: &str) {
    use zakuro_common::result::errors;
    let command = header.command_id();
    let (name, code) = match service {
        "nwm::UDS" | "dlp:SRVR" => ("WIRELESS_OFF", errors::UDS_WIRELESS_OFF),
        _ => ("NOT_CONNECTED", errors::NOT_CONNECTED),
    };
    if qa_trace(service, command) {
        log::info!("qa offline {service} command {command:04X} result={:08X}", code.0);
    }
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
    fn a_title_prepares_the_mii_selector_and_gets_its_mii() {
        use crate::services::apt::{SIGNAL_RESPONSE, SIGNAL_WAKEUP_BY_EXIT};
        const MII_SELECTOR: u32 = 0x402;
        let (mut system, buffer) = system_with_thread();
        let call = |system: &mut System, command: u16, words: &[u32]| {
            buffer.set(&mut system.memory, 0, Header::new(command, words.len() as u32, 0).0);
            for (i, &word) in words.iter().enumerate() {
                buffer.set(&mut system.memory, 1 + i as u32, word);
            }
            handle_request(system, Target::service("APT:A".into(), 0));
            assert_eq!(buffer.get(&mut system.memory, 1), 0);
            buffer.get(&mut system.memory, 2)
        };

        assert_eq!(call(&mut system, 0x0009, &[MII_SELECTOR]), 0);
        call(&mut system, 0x0018, &[MII_SELECTOR]);
        assert_eq!(call(&mut system, 0x0009, &[MII_SELECTOR]), 1);
        call(&mut system, 0x000C, &[0x300, MII_SELECTOR, 2, 0, 0, 0, 2, 0]);
        let response = system.services.apt.parameter.take().expect("an answer");
        assert_eq!((response.sender, response.signal), (MII_SELECTOR, SIGNAL_RESPONSE));

        call(&mut system, 0x001E, &[MII_SELECTOR, 0, 0, 0, 2, 0]);
        let result = system.services.apt.parameter.take().expect("a result");
        assert_eq!((result.sender, result.signal), (MII_SELECTOR, SIGNAL_WAKEUP_BY_EXIT));
        assert_eq!(result.buffer.len(), 0x84);
        assert_eq!(call(&mut system, 0x0009, &[MII_SELECTOR]), 0);
    }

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
        assert_eq!(is_registered(&mut system, 0x101), 1);
        buffer.set(&mut system.memory, 0, Header::new(0x0018, 1, 0).0);
        buffer.set(&mut system.memory, 1, 0x401);
        handle_request(&mut system, Target::service("APT:A".into(), 0));
        assert_eq!(is_registered(&mut system, 0x400), 1);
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
    fn download_play_child_query_works_with_wireless_off() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x000E, 1, 0).0);
        buffer.set(&mut system.memory, 1, 0);
        handle_request(&mut system, Target::service("dlp:SRVR".into(), 0));
        assert_eq!(buffer.header(&mut system.memory), Header::new(0x000E, 2, 0));
        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        assert_eq!(buffer.get(&mut system.memory, 2), 0);
    }

    #[test]
    fn account_uuid_generation_works_offline() {
        for service in ["act:u", "act:a"] {
            let (mut system, buffer) = system_with_thread();
            buffer.set(&mut system.memory, 0, Header::new(0x000D, 1, 0).0);
            buffer.set(&mut system.memory, 1, 0);
            handle_request(&mut system, Target::service(service.into(), 0));
            assert_eq!(buffer.header(&mut system.memory), Header::new(0x000D, 1, 0));
            assert_eq!(buffer.get(&mut system.memory, 1), 0);
        }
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
    fn ssl_initializes_offline() {
        let (mut system, buffer) = system_with_thread();
        buffer.set(&mut system.memory, 0, Header::new(0x0001, 0, 2).0);
        buffer.set(&mut system.memory, 1, 0x20);

        handle_request(&mut system, Target::service("ssl:C".into(), 0));

        assert_eq!(buffer.get(&mut system.memory, 1), 0);
        assert!(system.services.unimplemented.is_empty());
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
        assert_eq!(answer, mii_selector::result(&system.config.username));
    }
}
