use crate::arch::console_putchar;
use crate::sync::IrqSpinLock;
use core::fmt::{self, Write};

/// Level-7 leaf spinlock serializing UART byte emission across harts and IRQ contexts.
static CONSOLE_LOCK: IrqSpinLock<()> = IrqSpinLock::new_leveled((), 7, "Console");

struct RawStdout;

impl Write for RawStdout {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            console_putchar(b as usize);
        }
        Ok(())
    }
}

pub fn print(args: fmt::Arguments) {
    let _guard = CONSOLE_LOCK.lock();
    let _ = RawStdout.write_fmt(args);
}

pub fn write_bytes(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let _guard = CONSOLE_LOCK.lock();
    for &byte in bytes {
        console_putchar(byte as usize);
    }
}

pub(crate) fn flush_current_tty() {
    if let Some(task) = crate::task::current_task() {
        if let Some(process) = task.process.upgrade() {
            process.flush_tty();
        }
    }
}

#[macro_export]
macro_rules! print {
    ($fmt: literal $(, $($arg: tt)+)?) => {
        $crate::console::print(format_args!($fmt $(, $($arg)+)?))
    }
}

#[macro_export]
macro_rules! println {
    ($fmt: literal $(, $($arg: tt)+)?) => {
        $crate::console::print(format_args!(concat!($fmt, "\n") $(, $($arg)+)?))
    }
}
