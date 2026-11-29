use hx_abi::Errno;
use super::random::RandomFile;
use super::{stdio, File, OpenFlags};
use crate::mm::UserBuffer;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::any::Any;

pub(crate) const DEV_DEVICE: u64 = 1 << 20;

/// `/dev/null`：读永远 EOF，写直接丢弃
pub struct NullFile;

impl File for NullFile {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn mode(&self) -> u16 {
        0o20666
    }
    fn stat_identity(&self) -> Option<(u64, u64)> {
        Some((DEV_DEVICE, 301))
    }
    fn device_numbers(&self) -> Option<(u32, u32)> {
        Some((1, 3))
    }
    fn readable(&self) -> bool {
        true
    }
    fn writable(&self) -> bool {
        true
    }
    fn read(&self, _buf: UserBuffer) -> usize {
        0
    }
    fn write(&self, buf: UserBuffer) -> isize {
        buf.len() as isize
    }
    fn poll_readable(&self) -> bool {
        true
    }
    fn poll_writable(&self) -> bool {
        true
    }
    fn seek(&self, _offset: isize) -> isize {
        0
    }
    fn seek_to(&self, _pos: isize) -> isize {
        0
    }
}

/// `/dev/zero`：读返回全 0，写丢弃，且支持匿名语义的 mmap
pub struct ZeroFile;

impl File for ZeroFile {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn mode(&self) -> u16 {
        0o20666
    }
    fn is_zero_device(&self) -> bool {
        true
    }
    fn stat_identity(&self) -> Option<(u64, u64)> {
        Some((DEV_DEVICE, 302))
    }
    fn device_numbers(&self) -> Option<(u32, u32)> {
        Some((1, 5))
    }
    fn readable(&self) -> bool {
        true
    }
    fn writable(&self) -> bool {
        true
    }
    fn read(&self, buf: UserBuffer) -> usize {
        buf.fill_zero()
    }
    fn write(&self, buf: UserBuffer) -> isize {
        buf.len() as isize
    }
    fn seek(&self, _offset: isize) -> isize {
        0
    }
    fn seek_to(&self, _pos: isize) -> isize {
        0
    }
}

/// `/dev/full`：读返回全 0，写永远返回 ENOSPC(-28)
pub struct FullFile;

impl File for FullFile {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn mode(&self) -> u16 {
        0o20666
    }
    fn stat_identity(&self) -> Option<(u64, u64)> {
        Some((DEV_DEVICE, 305))
    }
    fn device_numbers(&self) -> Option<(u32, u32)> {
        Some((1, 7))
    }
    fn readable(&self) -> bool {
        true
    }
    fn writable(&self) -> bool {
        true
    }
    fn read(&self, buf: UserBuffer) -> usize {
        buf.fill_zero()
    }
    fn write(&self, _buf: UserBuffer) -> isize {
        Errno::ENOSPC.as_neg_isize()
    }
    fn seek(&self, _offset: isize) -> isize {
        0
    }
    fn seek_to(&self, _pos: isize) -> isize {
        0
    }
}

/// `/dev/rtc`, `/dev/rtc0`, `/dev/misc/rtc`：供 hwclock 等通过 RTC_RD_TIME 读取实时钟
pub struct RtcFile;

impl File for RtcFile {
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn mode(&self) -> u16 {
        0o20666
    }
    fn is_rtc(&self) -> bool {
        true
    }
    fn stat_identity(&self) -> Option<(u64, u64)> {
        Some((DEV_DEVICE, 308))
    }
    fn device_numbers(&self) -> Option<(u32, u32)> {
        Some((254, 0))
    }
    fn readable(&self) -> bool {
        true
    }
    fn writable(&self) -> bool {
        true
    }
    fn read(&self, _buf: UserBuffer) -> usize {
        0
    }
    fn write(&self, _buf: UserBuffer) -> isize {
        Errno::EINVAL.as_neg_isize()
    }
}

pub(super) fn dev_dir_exists(rel: &str) -> bool {
    matches!(rel, "" | "misc")
}

pub(super) fn dev_file_exists(rel: &str) -> bool {
    matches!(
        rel,
        "null"
            | "zero"
            | "full"
            | "tty"
            | "console"
            | "random"
            | "urandom"
            | "rtc"
            | "rtc0"
            | "misc/rtc"
            | "cpu_dma_latency"
    )
}

pub(super) fn open_dev_file(rel: &str, flags: OpenFlags) -> Option<Arc<dyn File + Send + Sync>> {
    let readable = !flags.contains(OpenFlags::WRONLY);
    let writable = flags.intersects(OpenFlags::WRONLY | OpenFlags::RDWR);
    Some(match rel {
        "null" | "cpu_dma_latency" => Arc::new(NullFile),
        "zero" => Arc::new(ZeroFile),
        "full" => Arc::new(FullFile),
        "tty" => Arc::new(stdio::ConsoleFile(readable, writable, 303)),
        "console" => Arc::new(stdio::ConsoleFile(readable, writable, 304)),
        "random" => Arc::new(RandomFile(306)),
        "urandom" => Arc::new(RandomFile(307)),
        "rtc" | "rtc0" | "misc/rtc" => Arc::new(RtcFile),
        _ => return None,
    })
}

pub(super) fn list_dev_dir(rel: &str) -> Vec<(String, u32, u8)> {
    if rel == "misc" {
        return alloc::vec![
            (String::from("."), 309, 2),
            (String::from(".."), 1, 2),
            (String::from("rtc"), 308, 3),
        ];
    }
    if !rel.is_empty() {
        return Vec::new();
    }
    alloc::vec![
        (String::from("null"), 301, 3),
        (String::from("zero"), 302, 3),
        (String::from("tty"), 303, 3),
        (String::from("console"), 304, 3),
        (String::from("full"), 305, 3),
        (String::from("random"), 306, 3),
        (String::from("urandom"), 307, 3),
        (String::from("rtc"), 308, 3),
        (String::from("rtc0"), 308, 3),
        (String::from("misc"), 309, 2),
        (String::from("cpu_dma_latency"), 310, 3),
    ]
}
