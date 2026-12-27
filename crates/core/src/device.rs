//! This computer's device id: what a viewer knows a host by, whatever address the router gave it
//! this time. Sent in discovery replies and the HelloAck (PROTOCOL.md); a viewer keeps the saved
//! password, display and window place with it.
//!
//! Made from the machine's own id (macOS: the hardware UUID, Windows: MachineGuid), so the host
//! started by the Windows system service and the one in the app agree, and a reinstall keeps it.
//! Hashed: the raw id doesn't go out on the network. Where there is none, a random one is kept
//! in the data folder.

use std::sync::OnceLock;

/// 32 hex digits, the same on every start of this computer.
pub fn id() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| match machine_id() {
        Some(m) => hash(&m),
        None => saved_random(),
    })
}

/// 128 bits from two FNV-1a passes with different starts: stable across builds and platforms
/// (std's hasher is not), and nothing needs it to be cryptographic.
fn hash(machine: &str) -> String {
    let fnv = |seed: &str| {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for b in seed.bytes().chain(machine.trim().to_ascii_lowercase().bytes()) {
            h ^= b as u64;
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    };
    format!("{:016x}{:016x}", fnv("uulan-device-a:"), fnv("uulan-device-b:"))
}

#[cfg(target_os = "macos")]
fn machine_id() -> Option<String> {
    let mut uuid = [0u8; 16];
    let wait = libc::timespec { tv_sec: 1, tv_nsec: 0 };
    if unsafe { libc::gethostuuid(uuid.as_mut_ptr(), &wait) } != 0 || uuid == [0; 16] {
        return None;
    }
    Some(uuid.iter().map(|b| format!("{b:02x}")).collect())
}

#[cfg(windows)]
fn machine_id() -> Option<String> {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let mut buf = [0u16; 128];
    let mut len = (buf.len() * 2) as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            w!("SOFTWARE\\Microsoft\\Cryptography"),
            w!("MachineGuid"),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    if !read.is_ok() {
        return None;
    }
    let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..n])).filter(|s| !s.trim().is_empty())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn machine_id() -> Option<String> {
    ["/etc/machine-id", "/var/lib/dbus/machine-id"]
        .iter()
        .find_map(|p| std::fs::read_to_string(p).ok())
        .filter(|s| !s.trim().is_empty())
}

/// A random id, kept in the data folder from the first time on.
fn saved_random() -> String {
    let path = crate::config::data_dir().map(|d| d.join("device-id"));
    if let Some(saved) = path.as_ref().and_then(|p| std::fs::read_to_string(p).ok()) {
        let saved = saved.trim();
        if saved.len() == 32 && saved.bytes().all(|b| b.is_ascii_hexdigit()) {
            return saved.to_string();
        }
    }
    let random = || {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        h.finish()
    };
    let id = format!("{:016x}{:016x}", random(), random());
    if let Some(p) = path {
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(p, &id);
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_id_is_stable_and_hides_the_machine_id() {
        let a = hash("4C4C4544-0042-3510-8051-B4C04F4A3432");
        assert_eq!(a.len(), 32);
        assert_eq!(a, hash("4c4c4544-0042-3510-8051-b4c04f4a3432\n"));
        assert_ne!(a, hash("4C4C4544-0042-3510-8051-B4C04F4A3433"));
        assert!(!a.contains("4c4c4544"));
        assert_eq!(id(), id());
        assert_eq!(id().len(), 32);
    }
}
