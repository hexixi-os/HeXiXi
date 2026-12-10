use crate::arch::console_getchar;
use crate::task::{current_task, suspend_current_and_run_next};
use alloc::vec::Vec;
use core::any::Any;
use hx_abi::{Errno, OpenFlags, SysResult};
use hx_vfs_core::{FileType, InodeMeta, IoBuffering, OpenFile};

const TTY_LINE_BUF_LIMIT: usize = 1024;

pub struct Stdin;

pub struct Stdout;

pub(crate) fn is_terminal(file: &dyn OpenFile) -> bool {
    file.as_any().is::<Stdin>() || file.as_any().is::<Stdout>() || super::devfs::is_terminal(file)
}

pub(super) fn read_console(buf: &mut [u8]) -> SysResult<usize> {
    crate::console::flush_current_tty();
    let mut count = 0;
    for slot in buf {
        let byte = loop {
            let byte = console_getchar();
            if byte != 0 && byte != usize::MAX {
                break byte;
            }
            if count > 0 {
                return Ok(count);
            }
            if crate::syscall::signal::current_termination_pending() {
                return Err(Errno::EINTR);
            }
            suspend_current_and_run_next();
        };
        *slot = byte as u8;
        count += 1;
    }
    Ok(count)
}

fn buffer_line_output(bytes: &[u8]) -> Option<Vec<u8>> {
    let process = current_task()?.process.upgrade()?;
    let mut inner = process.inner_exclusive_access();
    let line = &mut inner.tty_line_buf;
    if line.is_empty() && (bytes.ends_with(b"\n") || bytes.len() >= TTY_LINE_BUF_LIMIT) {
        return None;
    }
    line.extend_from_slice(bytes);
    if line.len() >= TTY_LINE_BUF_LIMIT || line.ends_with(b"\n") {
        Some(core::mem::take(line))
    } else if let Some(last_nl) = line.iter().rposition(|&byte| byte == b'\n') {
        Some(line.drain(..=last_nl).collect())
    } else {
        Some(Vec::new())
    }
}

pub(super) fn write_console(buf: &[u8]) -> usize {
    if buf.is_empty() {
        return 0;
    }
    let buffered = buffer_line_output(buf);
    let output = buffered.as_deref().unwrap_or(buf);
    if !output.is_empty() {
        crate::console::write_bytes(output);
    }
    buf.len()
}

fn terminal_metadata() -> InodeMeta {
    InodeMeta::new(0, 0, FileType::CharDevice, 0o666)
}

impl OpenFile for Stdin {
    fn metadata(&self) -> SysResult<InodeMeta> {
        Ok(terminal_metadata())
    }

    fn flags(&self) -> OpenFlags {
        OpenFlags::RDONLY
    }

    fn io_buffering(&self) -> IoBuffering {
        IoBuffering::Buffered
    }

    fn read(&self, buf: &mut [u8]) -> SysResult<usize> {
        read_console(buf)
    }

    fn write(&self, _buf: &[u8]) -> SysResult<usize> {
        Err(Errno::EBADF)
    }

    fn ioctl(&self, request: usize, arg: usize) -> SysResult<usize> {
        crate::syscall::fs::tty_ioctl(request, arg)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

impl OpenFile for Stdout {
    fn metadata(&self) -> SysResult<InodeMeta> {
        Ok(terminal_metadata())
    }

    fn flags(&self) -> OpenFlags {
        OpenFlags::WRONLY
    }

    fn io_buffering(&self) -> IoBuffering {
        IoBuffering::Buffered
    }

    fn read(&self, _buf: &mut [u8]) -> SysResult<usize> {
        Err(Errno::EBADF)
    }

    fn write(&self, buf: &[u8]) -> SysResult<usize> {
        Ok(write_console(buf))
    }

    fn ioctl(&self, request: usize, arg: usize) -> SysResult<usize> {
        crate::syscall::fs::tty_ioctl(request, arg)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
