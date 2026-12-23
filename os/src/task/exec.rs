//! Prepare a complete exec image without modifying any running task or its files.
use super::id::TaskUserRes;
use crate::arch::TrapFrameOps;
use crate::config::{PAGE_SIZE, USER_STACK_SIZE};
use crate::fs::Executable;
use crate::mm::{MemorySet, PhysPageNumExt, UserContextLease, VirtAddr, KERNEL_SPACE};
use crate::trap::{trap_handler, TrapContext};
use alloc::vec::Vec;
use hx_abi::{Errno, SysResult};

/// Only for the freshly mapped, private and prefaulted startup argument range.
/// No other task can see it or change the mappings during preparation.
struct StackWriter<'a> {
    memory: &'a mut MemorySet,
    bottom: usize,
    page: usize,
    bytes: &'a mut [u8],
}

impl StackWriter<'_> {
    fn write(&mut self, mut addr: usize, mut data: &[u8]) -> SysResult<()> {
        let top = self.bottom + USER_STACK_SIZE;
        if addr < self.bottom || addr > top || data.len() > top - addr {
            return Err(Errno::E2BIG);
        }
        while !data.is_empty() {
            let offset = addr % PAGE_SIZE;
            if self.page != addr - offset {
                let ppn = self.memory.translate(VirtAddr::from(addr).floor()).ok_or(Errno::EFAULT)?;
                self.bytes = ppn.get_bytes_array();
                self.page = addr - offset;
            }
            let n = (PAGE_SIZE - offset).min(data.len());
            self.bytes[offset..offset + n].copy_from_slice(&data[..n]);
            data = &data[n..];
            addr += n;
        }
        Ok(())
    }

    fn string(&mut self, sp: &mut usize, bytes: &[u8]) -> SysResult<usize> {
        *sp -= bytes.len() + 1;
        self.write(*sp, bytes)?;
        self.write(*sp + bytes.len(), &[0])?;
        Ok(*sp)
    }
}

pub(super) struct ExecImage {
    pub(super) memory: MemorySet,
    pub(super) context: UserContextLease,
    pub(super) stack_base: usize,
    pub(super) heap_base: usize,
}

impl ExecImage {
    pub(super) fn prepare(
        source: Executable,
        path: &str,
        exec_name: &str,
        args: &[Vec<u8>],
        envs: &[Vec<u8>],
        kernel_stack_top: usize,
        ids: [u32; 4],
    ) -> SysResult<Self> {
        const AUXV_ENTRIES: usize = 16;
        let (mut memory_set, elf) = MemorySet::from_exec(source, path)?;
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
            TaskUserRes::map_user_res(&mut memory_set, elf.stack_base, fixed_bytes + string_bytes)
                .ok_or(Errno::ENOMEM)?;
        // ---- 构造 Linux 进程启动栈 ----
        // 低地址 -> 高地址：argc | argv[..] | NULL | envp[..] | NULL | auxv | 字符串/程序头/随机数
        let mut sp = elf.stack_base + USER_STACK_SIZE;
        let mut stack = StackWriter {
            memory: &mut memory_set, bottom: elf.stack_base,
            page: usize::MAX, bytes: &mut [],
        };
        // Build the pointer vectors in their final order in one allocation.
        let mut words = Vec::new();
        words.try_reserve_exact(stack_words).map_err(|_| Errno::ENOMEM)?;
        words.resize(3 + args.len() + envs.len(), 0usize);
        words[0] = args.len();
        for (i, env) in envs.iter().enumerate().rev() {
            words[2 + args.len() + i] = stack.string(&mut sp, env)?;
        }
        for (i, arg) in args.iter().enumerate().rev() {
            words[1 + i] = stack.string(&mut sp, arg)?;
        }
        let execfn_addr = stack.string(&mut sp, exec_name.as_bytes())?;
        // ld.so derives the main executable's load bias from its mapped program table.
        let phdr_addr = if let Some(address) = elf.program_addr {
            address
        } else {
            sp -= elf.programs.len();
            sp -= sp % 8;
            stack.write(sp, &elf.programs)?;
            sp
        };

        // 3. AT_RANDOM 的 16 字节
        sp -= 16;
        let random_addr = sp;
        let mut random = [0u8; 16];
        for (i, byte) in random.iter_mut().enumerate() {
            *byte = (i as u8).wrapping_mul(37).wrapping_add(11);
        }
        stack.write(random_addr, &random)?;

        // 4. 数组区：argc / argv / envp / auxv 必须连续
        let auxv: [(usize, usize); AUXV_ENTRIES] = [
            (3, phdr_addr),
            (4, elf.program_entry_size()),
            (5, elf.program_count()),
            (6, PAGE_SIZE),
            (7, elf.interpreter_base),
            (9, elf.entry),
            (11, ids[0] as usize),
            (12, ids[1] as usize),
            (13, ids[2] as usize),
            (14, ids[3] as usize),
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
        for (tag, value) in auxv {
            words.push(tag);
            words.push(value);
        }
        debug_assert_eq!(words.len(), stack_words);
        for (i, word) in words.into_iter().enumerate() {
            stack.write(base + i * core::mem::size_of::<usize>(), &word.to_ne_bytes())?;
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
        })
    }
}
