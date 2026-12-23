mod irq;

use crate::arch::{self, TrapCause, TrapFrameOps};
use crate::syscall::syscall;
use crate::task::{check_signals_of_current, current_trap_cx};
use crate::timer::{check_timer, set_next_trigger};
use core::sync::atomic::Ordering;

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
    // This must run before the early exec-terminate exit below. That path
    // leaves user mode directly, and skipping the architecture hook would
    // leave the per-hart in-user/TLB-pending state set forever. A later IPI
    // shootdown would then wait for this hart to acknowledge a request it
    // can never observe.
    arch::on_user_trap();
    if let Some(task) = crate::task::current_task() {
        if task.exec_terminate.load(Ordering::Acquire) {
            crate::task::exit_current_and_run_next(0);
        }
    }
    let entered = arch::read_ticks() as u64;
    arch::install_kernel_trap(trap_from_kernel as *const () as usize);
    crate::task::current_task().unwrap().inner_exclusive_access().cpu_usage.trap(entered);
    let (cause, address, pc) = arch::trap_info();
    let mut restart = None;
    match cause {
        TrapCause::Syscall => {
            // jump to next instruction anyway
            let (id, args, syscall_pc) = {
                let cx = current_trap_cx();
                let syscall_pc = cx.pc();
                cx.set_pc(syscall_pc + 4);
                (cx.syscall_id(), cx.syscall_args(), syscall_pc)
            };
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
                crate::syscall::SYSCALL_RT_SIGRETURN
                    | crate::syscall::SYSCALL_EXEC
                    | crate::syscall::SYSCALL_EXECVEAT
            );
            if !replaced_context || result < 0 {
                // Successful exec and rt_sigreturn have installed the full context.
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
                PageFault::FileUnavailable(_) => handle_user_fault(cause, address, 7, 2),
                PageFault::Invalid => handle_user_fault(cause, address, 11, 1),
            }
        }
        TrapCause::AccessFault => {
            handle_user_fault(cause, address, 11, 1);
        }
        TrapCause::IllegalInstruction => {
            handle_user_fault(cause, pc, 4, 1);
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
            let action = crate::task::account_timer_tick();
            // 时间片轮转：仅在就绪队列有其它可运行任务且当前任务已运行足够时间片时让出 CPU，
            // 避免单任务基准测试空切产生抖动，也避免刚切入的子任务在残余 tick 上立刻被抢占。
            // Reschedule is forced for RT bandwidth throttling; Parked means the
            // deadline task already switched away and will resume here later.
            if matches!(action, crate::task::TimerTickAction::Reschedule)
                || (!matches!(action, crate::task::TimerTickAction::Parked)
                    && crate::task::has_ready_task()
                    && crate::task::current_should_yield())
            {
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
                if crate::task::current_should_yield() {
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
    if crate::syscall::signal::deliver_signal(restart) {
        if let Some((errno, msg)) = check_signals_of_current() {
            println!("[kernel] {}", msg);
            crate::task::exit_current_by_signal(-errno);
        }
    }
    trap_return();
}

#[no_mangle]
pub fn trap_return() -> ! {
    let (task, user_token, trap_cx, trap_cx_user_va, child_tid) = loop {
        if let Some(task) = crate::task::current_task() {
            if task.exec_terminate.load(core::sync::atomic::Ordering::Acquire) {
                crate::task::exit_current_and_run_next(0);
                unreachable!("exec sibling retired");
            }
        }
        if crate::task::current_process().group_exited.load(Ordering::Acquire) {
            crate::task::exit_current_by_signal(9);
            unreachable!("exited task resumed");
        }
        let task = crate::task::current_task().unwrap();
        let user_token = task.get_user_token();
        let mut inner = task.inner_exclusive_access();
        if inner.cpu_affinity & (1 << arch::hart_id()) == 0 {
            drop(inner);
            drop(task);
            crate::task::suspend_current_and_run_next();
            continue;
        }
        inner.cpu_usage.return_to_user(arch::read_ticks() as u64);
        let trap_cx = inner.get_trap_cx();
        #[cfg(target_arch = "riscv64")]
        let trap_cx_user_va = trap_cx as *mut TrapContext as usize;
        #[cfg(not(target_arch = "riscv64"))]
        let trap_cx_user_va = inner.res.as_ref().unwrap().trap_cx_user_va();
        let child_tid = inner.set_child_tid.take();
        drop(inner);
        break (task, user_token, trap_cx, trap_cx_user_va, child_tid);
    };
    if let Some(address) = child_tid {
        let _ = crate::mm::try_write_user(user_token, address as *mut i32, task.linux_tid() as i32);
    }
    drop(task);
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
