//! Prepare a complete exec image without modifying any running task or its files.
use super::id::TaskUserRes;
use crate::arch::TrapFrameOps;
use crate::config::{PAGE_SIZE, USER_STACK_SIZE};
use crate::fs::Executable;
use crate::mm::{write_user, MemorySet, PhysPageNumExt, UserContextLease, KERNEL_SPACE};
use crate::trap::{trap_handler, TrapContext};
use alloc::vec::Vec;
use hx_abi::{Errno, SysResult};

pub(super) struct ExecImage {
    pub(super) memory: MemorySet,
    pub(super) context: UserContextLease,
    pub(super) stack_base: usize,
    pub(super) heap_base: usize,
    pub(super) identity_auxv: usize,
}

impl ExecImage {
    pub(super) fn prepare(
        source: Executable,
        path: &str,
        exec_name: &str,
        args: &[Vec<u8>],
        envs: &[Vec<u8>],
        kernel_stack_top: usize,
    ) -> SysResult<Self> {
        const AUXV_ENTRIES: usize = 16;
        let (mut memory_set, elf) = MemorySet::from_exec(source, path)?;
        let new_token = memory_set.token();
        let heap_start = 0x2000_0000.max(elf.stack_base + USER_STACK_SIZE + PAGE_SIZE);
        // A fixed-address interpreter can already occupy the usual heap start.
        let heap_base = memory_set
            .find_vacant((heap_start / PAGE_SIZE).into(), 1)
            .ok_or(Errno::ENOMEM)?
            .start
            .0
            * PAGE_SIZE;
        let string_bytes = args
            .iter()
            .chain(envs)
            .try_fold(0usize, |total, s| total.checked_add(s.len() + 1))
            .ok_or(Errno::E2BIG)?;
        let stack_words = 3 + args.len() + envs.len() + AUXV_ENTRIES * 2;
        // Leave room for AT_RANDOM and the two alignment adjustments.
        let phdr_copy_bytes = if elf.program_addr.is_some() {
            0
        } else {
            elf.programs.len()
        };
        let fixed_bytes = phdr_copy_bytes
            + stack_words * core::mem::size_of::<usize>()
            + exec_name.len()
            + 1
            + 16
            + 7
            + 15;
        if fixed_bytes > USER_STACK_SIZE || string_bytes > USER_STACK_SIZE - fixed_bytes {
            return Err(Errno::E2BIG); // E2BIG
        }
        // 信号投递用的用户页：可执行 stub + 保存的 trap context
        crate::syscall::signal::setup_signal_pages(&mut memory_set);
        let context =
            TaskUserRes::map_user_res(&mut memory_set, elf.stack_base).ok_or(Errno::ENOMEM)?;
        // ---- 构造 Linux 进程启动栈 ----
        // 低地址 -> 高地址：argc | argv[..] | NULL | envp[..] | NULL | auxv | 字符串/程序头/随机数
        let mut sp = elf.stack_base + USER_STACK_SIZE;
        let argc = args.len();

        // 环境变量字符串（和参数字符串一样放高地址）
        let mut env_ptrs: Vec<usize> = Vec::with_capacity(envs.len());
        for env in envs.iter().rev() {
            sp -= env.len() + 1;
            let mut ep = sp;
            for c in env {
                write_user(new_token, ep as *mut u8, *c);
                ep += 1;
            }
            write_user(new_token, ep as *mut u8, 0);
            env_ptrs.push(sp);
        }
        env_ptrs.reverse();

        // 1. 参数字符串（先放到高地址区）
        let mut arg_ptrs: Vec<usize> = Vec::with_capacity(argc);
        for arg in args.iter().rev() {
            sp -= arg.len() + 1;
            let mut p = sp;
            for c in arg {
                write_user(new_token, p as *mut u8, *c);
                p += 1;
            }
            write_user(new_token, p as *mut u8, 0);
            arg_ptrs.push(sp);
        }
        arg_ptrs.reverse();

        sp -= exec_name.len() + 1;
        let execfn_addr = sp;
        for (i, byte) in exec_name.bytes().chain(core::iter::once(0)).enumerate() {
            write_user(new_token, (execfn_addr + i) as *mut u8, byte);
        }
        // ld.so derives the main executable's load bias from its mapped program table.
        let phdr_addr = if let Some(address) = elf.program_addr {
            address
        } else {
            sp -= elf.programs.len();
            sp -= sp % 8;
            for (i, &byte) in elf.programs.iter().enumerate() {
                write_user(new_token, (sp + i) as *mut u8, byte);
            }
            sp
        };

        // 3. AT_RANDOM 的 16 字节
        sp -= 16;
        let random_addr = sp;
        for i in 0..16usize {
            let byte = (i as u8).wrapping_mul(37).wrapping_add(11);
            write_user(new_token, (random_addr + i) as *mut u8, byte);
        }

        // 4. 数组区：argc / argv / envp / auxv 必须连续
        let auxv: [(usize, usize); AUXV_ENTRIES] = [
            (3, phdr_addr),
            (4, elf.program_entry_size()),
            (5, elf.program_count()),
            (6, PAGE_SIZE),
            (7, elf.interpreter_base),
            (9, elf.entry),
            (11, 0), // Filled after the sibling barrier, before publication.
            (12, 0),
            (13, 0),
            (14, 0),
            (23, 0),
            (25, random_addr),
            (31, execfn_addr),
            (17, 100),
            (16, 0),
            (0, 0),
        ];
        sp -= stack_words * core::mem::size_of::<usize>();
        sp -= sp % 16;
        let base = sp;
        let mut identity_auxv = 0;
        let sz = core::mem::size_of::<usize>();
        write_user(new_token, base as *mut usize, argc);
        for i in 0..argc {
            write_user(new_token, (base + (1 + i) * sz) as *mut usize, arg_ptrs[i]);
        }
        write_user(new_token, (base + (1 + argc) * sz) as *mut usize, 0);
        for (i, p) in env_ptrs.iter().enumerate() {
            write_user(new_token, (base + (2 + argc + i) * sz) as *mut usize, *p);
        }
        let envc = env_ptrs.len();
        write_user(new_token, (base + (2 + argc + envc) * sz) as *mut usize, 0);
        for (i, (t, v)) in auxv.iter().enumerate() {
            if *t == 11 { // First of the four consecutive identity entries.
                identity_auxv = base + (3 + argc + envc + i * 2 + 1) * sz;
            }
            write_user(
                new_token,
                (base + (3 + argc + envc + i * 2) * sz) as *mut usize,
                *t,
            );
            write_user(
                new_token,
                (base + (4 + argc + envc + i * 2) * sz) as *mut usize,
                *v,
            );
        }
        let trap_cx = TrapContext::new_user(
            elf.start_entry,
            base,
            KERNEL_SPACE.lock().token(),
            kernel_stack_top,
            trap_handler as *const () as usize,
        );
        *context.ppn().get_mut::<TrapContext>() = trap_cx;
        Ok(Self {
            memory: memory_set,
            context,
            stack_base: elf.stack_base,
            heap_base,
            identity_auxv,
        })
    }
}
