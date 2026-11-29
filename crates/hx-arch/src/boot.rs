//! Boot-time firmware/platform information parsed by architecture backends
//! (FDT on RISC-V64, QEMU `fw_cfg` on LoongArch64).

/// Platform parameters discovered during early boot.
#[derive(Debug, Clone, Copy, Default)]
pub struct BootInfo {
    /// End of usable physical RAM reported by firmware, if available.
    pub ram_end: Option<usize>,
    /// Timer tick frequency in Hz reported by firmware, if available.
    pub timebase_freq: Option<usize>,
    /// Whether the harness requested legacy competition image compatibility.
    pub legacy_oscomp_image: bool,
    /// Bitmask of enabled CPU harts discovered from firmware (for SMP bring-up).
    pub hart_mask: usize,
    oscomp_group: [u8; 32],
}

impl BootInfo {
    /// Optional competition test group name passed via kernel command line or `fw_cfg`.
    pub fn oscomp_group(&self) -> Option<&str> {
        let end = self.oscomp_group.iter().position(|&byte| byte == 0)?;
        if end == 0 {
            None
        } else {
            core::str::from_utf8(&self.oscomp_group[..end]).ok()
        }
    }

    /// Store an ASCII competition group name (marking invalid names explicitly).
    pub fn set_oscomp_group(&mut self, group: &[u8]) {
        let group =
            if group.is_empty() || group.len() >= self.oscomp_group.len() || !group.is_ascii() {
                b"<invalid>"
            } else {
                group
            };
        self.oscomp_group = [0; 32];
        self.oscomp_group[..group.len()].copy_from_slice(group);
    }

    /// Parse whitespace-separated `key=value` boot arguments (e.g., FDT `/chosen/bootargs`).
    pub fn parse_bootargs(&mut self, args: &[u8]) {
        let args = args.split(|&byte| byte == 0).next().unwrap_or_default();
        for arg in args.split(|byte| byte.is_ascii_whitespace()) {
            if let Some(group) = arg.strip_prefix(b"oscomp.group=") {
                self.set_oscomp_group(group);
            } else if let Some(value) = arg.strip_prefix(b"oscomp.legacy=") {
                self.legacy_oscomp_image = value == b"1";
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bootargs_extracts_group_and_legacy_flag() {
        let mut info = BootInfo::default();
        assert_eq!(info.oscomp_group(), None);
        assert!(!info.legacy_oscomp_image);

        info.parse_bootargs(b"console=ttyS0 oscomp.group=basic-musl oscomp.legacy=1\0extra");
        assert_eq!(info.oscomp_group(), Some("basic-musl"));
        assert!(info.legacy_oscomp_image);

        info.parse_bootargs(b"oscomp.legacy=0");
        assert!(!info.legacy_oscomp_image);
    }
}
