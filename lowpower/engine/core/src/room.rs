//! No rooms in this build, see wireless.

pub const PORT: u16 = 24872;

pub fn local_address() -> Option<std::net::IpAddr> {
    None
}
