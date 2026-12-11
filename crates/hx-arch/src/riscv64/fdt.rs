//! Flattened Device Tree (FDT) parser for RISC-V64 QEMU virt boot discovery.

use crate::boot::BootInfo;

fn read_be32(addr: usize) -> u32 {
    unsafe { u32::from_be(core::ptr::read_volatile(addr as *const u32)) }
}

fn read_be64(addr: usize) -> u64 {
    let hi = read_be32(addr) as u64;
    let lo = read_be32(addr + 4) as u64;
    (hi << 32) | lo
}

/// Parse RAM bounds, timer frequency, bootargs, and online hart mask from `BOOT_DTB`.
pub fn detect_boot_info() -> BootInfo {
    extern "C" {
        static BOOT_DTB: usize;
    }
    let dtb_pa = unsafe { BOOT_DTB };
    let mut info = BootInfo::default();
    if dtb_pa < 0x8000_0000 || dtb_pa >= 0x1_0000_0000 {
        return info;
    }
    let dtb = crate::phys_to_virt(dtb_pa);
    if read_be32(dtb) != 0xd00d_feed {
        return info;
    }
    let off_struct = read_be32(dtb + 8) as usize;
    let off_strings = read_be32(dtb + 12) as usize;
    let mut p = dtb + off_struct;

    let mut depth = 0usize;
    let mut addr_cells = 2usize;
    let mut size_cells = 2usize;
    let mut node_is_memory = false;
    let mut node_is_chosen = false;
    let mut max_end = 0usize;
    let mut cpus = false;
    let mut cpu: Option<(Option<usize>, bool)> = None;

    loop {
        let token = read_be32(p);
        p += 4;
        match token {
            1 => {
                // FDT_BEGIN_NODE
                let name_start = p;
                let mut n = 0;
                while unsafe { *(name_start as *const u8).add(n) } != 0 {
                    n += 1;
                }
                let name = unsafe {
                    core::str::from_utf8(core::slice::from_raw_parts(name_start as *const u8, n))
                        .unwrap_or("")
                };
                p = (name_start + n + 1 + 3) & !3;
                depth += 1;
                if depth == 2 && (name.starts_with("memory") || name.contains("memory@")) {
                    node_is_memory = true;
                }
                if depth == 2 {
                    node_is_chosen = name == "chosen";
                    cpus = name == "cpus";
                }
                if cpus && depth == 3 && name.starts_with("cpu@") {
                    cpu = Some((None, true));
                }
            }
            2 => {
                // FDT_END_NODE
                if depth == 3 {
                    if let Some((Some(hart), true)) = cpu.take() {
                        if hart < usize::BITS as usize {
                            info.hart_mask |= 1usize << hart;
                        }
                    }
                }
                if depth == 2 {
                    node_is_memory = false;
                    node_is_chosen = false;
                    cpus = false;
                }
                depth = depth.saturating_sub(1);
            }
            3 => {
                // FDT_PROP
                let len = read_be32(p) as usize;
                let nameoff = read_be32(p + 4) as usize;
                let value = p + 8;
                p = (value + len + 3) & !3;
                let q = dtb + off_strings + nameoff;
                let mut nlen = 0;
                while unsafe { *(q as *const u8).add(nlen) } != 0 {
                    nlen += 1;
                }
                let pname = unsafe {
                    core::str::from_utf8(core::slice::from_raw_parts(q as *const u8, nlen))
                        .unwrap_or("")
                };
                if depth == 1 {
                    match pname {
                        "#address-cells" if len >= 4 => addr_cells = read_be32(value) as usize,
                        "#size-cells" if len >= 4 => size_cells = read_be32(value) as usize,
                        _ => {}
                    }
                }
                if depth == 2 && node_is_chosen && pname == "bootargs" && len <= 4096 {
                    let args = unsafe { core::slice::from_raw_parts(value as *const u8, len) };
                    info.parse_bootargs(args);
                }
                if depth == 2 && cpus && pname == "timebase-frequency" {
                    let freq = match len {
                        4 => read_be32(value) as usize,
                        8 => read_be64(value) as usize,
                        _ => 0,
                    };
                    if freq >= 1_000 {
                        info.timebase_freq = Some(freq);
                    }
                }
                if depth == 3 {
                    if let Some((hart, enabled)) = cpu.as_mut() {
                        match pname {
                            "reg" if len == 4 => *hart = Some(read_be32(value) as usize),
                            "reg" if len == 8 => *hart = Some(read_be64(value) as usize),
                            "status" => {
                                let status = unsafe {
                                    core::slice::from_raw_parts(value as *const u8, len)
                                };
                                *enabled = matches!(status, b"okay\0" | b"ok\0");
                            }
                            _ => {}
                        }
                    }
                }
                if node_is_memory && pname == "reg" {
                    let entry = addr_cells + size_cells;
                    if entry > 0 {
                        let mut i = 0;
                        while i + entry <= len / 4 {
                            let base_off = value + i * 4;
                            let base = if addr_cells == 2 {
                                read_be64(base_off) as usize
                            } else {
                                read_be32(base_off) as usize
                            };
                            let size_off = base_off + addr_cells * 4;
                            let size = if size_cells == 2 {
                                read_be64(size_off) as usize
                            } else {
                                read_be32(size_off) as usize
                            };
                            let end = base.saturating_add(size);
                            if base <= 0x8000_0000 && end > 0x8000_0000 && end > max_end {
                                max_end = end;
                            }
                            i += entry;
                        }
                    }
                }
            }
            4 => {} // FDT_NOP
            9 => break,
            _ => break,
        }
    }
    if max_end > 0 {
        info.ram_end = Some(max_end);
    }
    info
}
