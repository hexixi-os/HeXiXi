use super::File;
use crate::arch::console_getchar;
use crate::mm::UserBuffer;
use crate::task::suspend_current_and_run_next;
use alloc::vec::Vec;

const TTY_LINE_BUF_LIMIT: usize = 1024;

pub struct Stdin;

pub struct Stdout;

pub struct ConsoleFile(pub bool, pub bool, pub u64);

impl File for ConsoleFile {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn is_tty(&self) -> bool {
        true
    }
    fn readable(&self) -> bool {
        self.0
    }
    fn writable(&self) -> bool {
        self.1
    }
    fn read(&self, buf: UserBuffer) -> usize {
        Stdin.read(buf)
    }
    fn write(&self, buf: UserBuffer) -> isize {
        Stdout.write(buf)
    }
    fn mode(&self) -> u16 {
        0o20666
    }
    fn stat_identity(&self) -> Option<(u64, u64)> {
        Some((super::DEV_DEVICE, self.2))
    }
}

impl File for Stdin {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn mode(&self) -> u16 {
        0o20666
    }
    fn is_tty(&self) -> bool {
        true
    }
    fn readable(&self) -> bool {
        true
    }
    fn writable(&self) -> bool {
        false
    }
    fn read(&self, user_buf: UserBuffer) -> usize {
        crate::console::flush_current_tty();
        // 支持任意长度的读：阻塞等到第一个字符，之后尽量读满
        let mut n = 0usize;
        for slot in user_buf {
            let c = loop {
                let c = console_getchar();
                if c != 0 && c != usize::MAX {
                    break c;
                }
                if n > 0 {
                    return n;
                }
                suspend_current_and_run_next();
            };
            slot.write(c as u8);
            n += 1;
        }
        n
    }
    fn write(&self, _user_buf: UserBuffer) -> isize {
        panic!("Cannot write to stdin!");
    }
}

impl File for Stdout {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn mode(&self) -> u16 {
        0o20666
    }
    fn is_tty(&self) -> bool {
        true
    }
    fn readable(&self) -> bool {
        false
    }
    fn writable(&self) -> bool {
        true
    }
    fn read(&self, _user_buf: UserBuffer) -> usize {
        panic!("Cannot read from stdout!");
    }
    fn write(&self, user_buf: UserBuffer) -> isize {
        let total = user_buf.len();
        if total == 0 {
            return 0;
        }
        // Copy user payload into a kernel buffer before acquiring any PCB or console lock
        // (docs/ARCHITECTURE.md §4 Redline 2).
        let mut chunk = Vec::with_capacity(total.min(4096));
        let mut scratch = Vec::new();
        for buffer in user_buf.buffers.iter() {
            buffer.read_with(&mut scratch, |slice| chunk.extend_from_slice(slice));
        }

        let to_emit = if let Some(task) = crate::task::current_task() {
            if let Some(process) = task.process.upgrade() {
                if let Some(mut inner) = process.try_inner_exclusive_access() {
                    if inner.tty_line_buf.is_empty()
                        && (chunk.ends_with(b"\n") || chunk.len() >= TTY_LINE_BUF_LIMIT)
                    {
                        chunk
                    } else {
                        inner.tty_line_buf.extend_from_slice(&chunk);
                        if inner.tty_line_buf.len() >= TTY_LINE_BUF_LIMIT
                            || inner.tty_line_buf.ends_with(b"\n")
                        {
                            core::mem::take(&mut inner.tty_line_buf)
                        } else if let Some(last_nl) =
                            inner.tty_line_buf.iter().rposition(|&b| b == b'\n')
                        {
                            inner.tty_line_buf.drain(..=last_nl).collect()
                        } else {
                            Vec::new()
                        }
                    }
                } else {
                    chunk
                }
            } else {
                chunk
            }
        } else {
            chunk
        };

        if !to_emit.is_empty() {
            crate::console::write_bytes(&to_emit);
        }
        total as isize
    }
}
