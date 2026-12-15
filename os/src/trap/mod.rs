mod irq;

use crate::arch::{self, TrapCause, TrapFrameOps};
use crate::syscall::syscall;
use crate::task::{check_signals_of_current, current_trap_cx};
use crate::timer::{check_timer, set_next_trigger};

pub use irq::{dispatch_external_irqs, init_irq_boot_cpu, register_irq};
#[cfg(feature = "smp")]
pub use irq::init_irq_secondary_cpu;

pub fn init() {
    arch::install_kernel_trap(trap_from_kernel as *const () as usize);
}

pub use arch::enable_timer_interrupt;
pub use arch::TrapContext;

/// 用户态非法访问诊断。是否杀进程由调用方决定：
/// 用户注册了 SIGSEGV handler 时应该投递 handler（lat_sig 的 prot 用例就靠这个）。
fn report_user_fault(cause: TrapCause, stval: usize) {
    let cx = current_trap_cx();
    println!(
        "[fault] pid={} {:?} sepc={:#x} stval={:#x} sp={:#x} ra={:#x} s0={:#x}",
        crate::task::current_process().getpid(),
        cause,
        cx.pc(),
        stval,
        cx.sp(),
        cx.ra(),
        cx.fp()
    );
}

fn handle_user_fault(cause: TrapCause, stval: usize, signo: usize, code: i32) {
    if !crate::task::current_has_handler(signo) {
        report_user_fault(cause, stval);
    }
    crate::syscall::signal::queue_fault(signo, code, stval);
}

#[no_mangle]
pub fn trap_handler() -> ! {
    let entered = arch::read_ticks() as u64;
    arch::on_user_trap();
    arch::install_kernel_trap(trap_from_kernel as *const () as usize);
    let (cause, address, pc) = arch::trap_info();
    // Batch accounting and argument capture. Only copied register values
    // survive this block; neither a task pin nor a guard crosses dispatch.
    let call = {
        let task = crate::task::current_task().unwrap();
        let mut inner = task.inner_exclusive_access();
        inner.cpu_usage.trap(entered);
        matches!(cause, TrapCause::Syscall).then(|| {
            let cx = inner.get_trap_cx();
            let syscall_pc = cx.pc();
            cx.set_pc(syscall_pc + 4);
            (cx.syscall_id(), cx.syscall_args(), syscall_pc)
        })
    };
    // 在别人的内核栈上析构已退出线程（不能在自己的栈上析构）
    crate::task::drain_recycled_tasks();
    let mut restart = None;
    match cause {
        TrapCause::Syscall => {
            let (id, args, syscall_pc) = call.unwrap();
            let result = syscall(id, args);
            // cx is changed during sys_exec, so we have to fetch it again
            let (cx, pinned_file) = {
                let task = crate::task::current_task().unwrap();
                let mut inner = task.inner_exclusive_access();
                inner.buffered_io = None;
                if !inner.user_io_frames.is_empty() {
                    inner.user_io_frames.clear();
                }
                (inner.get_trap_cx(), inner.user_io_file.take())
            };
            drop(pinned_file);
            let replaced_context = matches!(
                id,
                crate::syscall::SYSCALL_RT_SIGRETURN | crate::syscall::SYSCALL_EXEC | crate::syscall::SYSCALL_EXECVEAT
            );
            if !replaced_context || result < 0 {
                // Successful execve and rt_sigreturn have installed the full context.
                cx.set_return_value(result as usize);
            }
            if result == -4 && crate::syscall::restartable_syscall(id, args) {
                restart = Some(crate::syscall::signal::Restart {
                    pc: syscall_pc,
                    args,
                    when_caught: id != crate::syscall::SYSCALL_RT_SIGSUSPEND,
                });
            }
        }
        TrapCause::StorePageFault | TrapCause::LoadPageFault | TrapCause::InstructionPageFault => {
            use crate::mm::{MapPermission, PageFault};
            let access = match cause {
                TrapCause::StorePageFault => MapPermission::W,
                TrapCause::InstructionPageFault => MapPermission::X,
                _ => MapPermission::R,
            };
            match crate::mm::handle_user_page_fault(address, access) {
                PageFault::Resolved => {
                    arch::local_flush_tlb_page(address);
                    trap_return();
                }
                PageFault::FileUnavailable => handle_user_fault(cause, address, 7, 2),
                PageFault::Invalid => handle_user_fault(cause, address, 11, 1),
            }
        }
        TrapCause::AccessFault => {
            handle_user_fault(cause, address, 11, 1);
        }
        TrapCause::IllegalInstruction => {
            if !current_trap_cx().retry_disabled_extension() {
                handle_user_fault(cause, pc, 4, 1);
            }
        }
        TrapCause::Breakpoint => handle_user_fault(cause, pc, 5, 1),
        TrapCause::FloatingPoint => handle_user_fault(cause, pc, 8, 1),
        TrapCause::TimerInterrupt => {
            {
                #[cfg(feature = "lockdep")]
                let _irq = hx_sync::lockdep::enter_interrupt();
                check_timer();
                set_next_trigger();
            }
            // 时间片轮转：仅在就绪队列有其它可运行任务且当前任务已运行足够时间片时让出 CPU，
            // 避免单任务基准测试空切产生抖动，也避免刚切入的子任务在残余 tick 上立刻被抢占。
            if crate::task::has_ready_task() && crate::task::current_slice_elapsed() {
                crate::task::suspend_current_and_run_next();
            }
        }
        TrapCause::ExternalInterrupt(_) => {
            irq::dispatch_external_irqs();
        }
        TrapCause::SoftwareInterrupt => {
            {
                #[cfg(feature = "lockdep")]
                let _irq = hx_sync::lockdep::enter_interrupt();
                arch::handle_software_interrupt();
            }
            if crate::task::has_ready_task() {
                if crate::task::current_slice_elapsed() {
                    crate::task::suspend_current_and_run_next();
                } else {
                    crate::timer::arm_within_ms(5);
                }
            }
        }
        TrapCause::Unknown(raw) => {
            panic!("Unsupported trap {:#x}, stval = {:#x}!", raw, address);
        }
    }
    // Deliver interval signals on the return-to-user path, outside the timer IRQ work.
    if matches!(cause, TrapCause::TimerInterrupt) {
        crate::syscall::signal::check_alarm();
    }
    finish_user_return(true, restart)
}

#[no_mangle]
pub fn trap_return() -> ! {
    // Initial dispatch and resolved page faults do not deliver a signal here.
    finish_user_return(false, None)
}

fn finish_user_return(mut check_delivery: bool, restart: Option<crate::syscall::signal::Restart>) -> ! {
    enum SlowPath {
        Signals { deliver: bool },
        Exit,
        Migrate,
        ChildTid(usize),
    }
    let (user_token, trap_cx, trap_cx_user_va) = loop {
        let task = crate::task::current_task().unwrap();
        let slow = {
            // One snapshot for the no-signal fast path, group exit, affinity
            // and return registers. Never call a slow path under either lock.
            let process = task.process.upgrade().unwrap();
            let group = process.inner_exclusive_access();
            let mut inner = task.inner_exclusive_access();
            let dying = group.group_exit.is_some() || group.exec_retires(&task);
            let deliver = check_delivery && (dying || restart.is_some()
                || crate::syscall::signal::needs_delivery(&group, &inner));
            if deliver || (check_delivery && !group.signals.is_empty()) {
                SlowPath::Signals { deliver }
            } else if dying {
                SlowPath::Exit
            } else if inner.cpu_affinity & (1 << arch::hart_id()) == 0 {
                SlowPath::Migrate
            } else if let Some(address) = inner.set_child_tid.take() {
                SlowPath::ChildTid(address)
            } else {
                inner.cpu_usage.return_to_user(arch::read_ticks() as u64);
                break (inner.user_token(), inner.get_trap_cx(), inner.res.as_ref().unwrap().trap_cx_user_va());
            }
        };
        // Recheck exit and affinity after any slow path. Signal delivery is
        // one-shot: do not install a second handler on the same return.
        check_delivery = false;
        match slow {
            SlowPath::Signals { deliver } => {
                drop(task);
                if !deliver || crate::syscall::signal::deliver_signal(restart) {
                    if let Some((errno, msg)) = check_signals_of_current() {
                        println!("[kernel] {}", msg);
                        crate::task::exit_current_by_signal(-errno);
                    }
                }
            }
            SlowPath::Exit => {
                drop(task);
                crate::syscall::signal::check_fatal_current();
                unreachable!("exited task resumed");
            }
            SlowPath::Migrate => {
                drop(task);
                crate::task::suspend_current_and_run_next();
            }
            SlowPath::ChildTid(address) => {
                let _ = crate::mm::write_tid_word(&task.mm(), address, task.linux_tid() as i32);
            }
        }
    };
    unsafe {
        arch::return_to_user(
            trap_cx,
            trap_cx_user_va,
            user_token,
            || {},
        )
    }
}

#[no_mangle]
pub fn trap_from_kernel() -> ! {
    use core::fmt::Write;
    let (cause, address, pc) = arch::trap_info();

    /// 裸串口 writer：panic 时堆可能已损坏，不能用 println!
    struct RawConsole;
    impl Write for RawConsole {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            for b in s.bytes() {
                crate::arch::console_putchar(b as usize);
            }
            Ok(())
        }
    }

    let mut c = RawConsole;
    let pid = crate::task::current_task()
        .map(|t| t.process.upgrade().map(|p| p.getpid()).unwrap_or(0))
        .unwrap_or(0);
    let _ = write!(
        c,
        "\n[kfault] scause={:?} stval={:#x} sepc={:#x} pid={} last_sys={}\n",
        cause,
        address,
        pc,
        pid,
        crate::syscall::LAST_SYSCALL.load(core::sync::atomic::Ordering::Relaxed)
    );
    let _ = write!(c, "[kfault] last syscalls:");
    for i in 0..8 {
        let v = crate::syscall::LAST_SYSCALLS[i].load(core::sync::atomic::Ordering::Relaxed);
        let _ = write!(c, " {}", v);
    }
    let _ = write!(c, "\n");
    panic!("a trap {:?} from kernel!", cause);
}
