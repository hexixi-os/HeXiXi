use hx_abi::SysResult;
use super::user_abi::{abi_bytes, read_abi};
use hx_abi::{EpollEvent, Errno, OpenFlags};
use super::fs::{file_by_fd, poll_deadline, poll_file, poll_wait, with_io_file, PollRegistrations};
use super::net::install;
use crate::fs::OpenFile;
use crate::mm::{translated_byte_buffer, MapPermission, UserBuffer};
use crate::sync::IrqSpinLock;
use crate::task::current_user_token;
use alloc::{
    collections::VecDeque,
    sync::{Arc, Weak},
};

const EPOLL_CLOEXEC: usize = 0x80000;
const EPOLL_CTL_ADD: usize = 1;
const EPOLL_CTL_DEL: usize = 2;
const EPOLL_CTL_MOD: usize = 3;
const EPOLLERR_HUP: u32 = 8 | 16;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
const IN_EVENTS: u32 = 1 | 8 | 16 | 0x40 | 0x2000;
const OUT_EVENTS: u32 = 4 | 0x100;
const SUPPORTED_EVENTS: u32 = 0x2000 | 0x1ff | EPOLLONESHOT | EPOLLET;
const EVENT_SIZE: usize = core::mem::size_of::<EpollEvent>();
const MAX_WATCHES: usize = 1024;

#[derive(Clone)]
struct Watch {
    fd: usize,
    file: Weak<dyn OpenFile>,
    events: u32,
    data: u64,
    enabled: bool,
    edge_reported: bool,
    last_events: u32,
    last_in_gen: u64,
    last_out_gen: u64,
}

pub struct Epoll {
    watches: IrqSpinLock<VecDeque<Watch>>,
}

impl Watch {
    fn probe(&self, registrations: Option<&mut PollRegistrations>) -> (u32, u64, u64) {
        if !self.enabled {
            return (0, self.last_in_gen, self.last_out_gen);
        }
        self.file.upgrade().map_or((0, 0, 0), |file| {
            let active = u32::from(poll_file(file.as_ref(), self.events as u16, registrations)) & (self.events | EPOLLERR_HUP);
            let (in_gen, out_gen) = file.pollable().map_or((0, 0), |p| p.poll_generations());
            (active, in_gen, out_gen)
        })
    }

    fn edge_ready(&self, active: u32, in_gen: u64, out_gen: u64) -> bool {
        if active == 0 {
            return false;
        }
        if self.events & EPOLLET == 0 {
            return true;
        }
        !self.edge_reported
            || (active & !self.last_events) != 0
            || ((active & IN_EVENTS) != 0 && in_gen != self.last_in_gen)
            || ((active & OUT_EVENTS) != 0 && out_gen != self.last_out_gen)
    }

    fn ready(&self) -> u32 {
        let (active, in_gen, out_gen) = self.probe(None);
        if self.edge_ready(active, in_gen, out_gen) {
            active
        } else {
            0
        }
    }
}

impl Epoll {
    fn ctl(
        &self,
        op: usize,
        fd: usize,
        target: Arc<dyn OpenFile>,
        pointer: usize,
    ) -> SysResult<()> {
        if !matches!(op, EPOLL_CTL_ADD | EPOLL_CTL_DEL | EPOLL_CTL_MOD)
            || target.as_any().is::<Epoll>()
        {
            return Err(Errno::EINVAL);
        }
        if target.pollable().is_none() {
            return Err(Errno::EPERM);
        }
        let target = Arc::downgrade(&target);
        let event = if op == EPOLL_CTL_DEL {
            None
        } else {
            let event = read_abi::<EpollEvent>(current_user_token(), pointer as *const u8)?;
            if event.events & !SUPPORTED_EVENTS != 0 {
                return Err(Errno::EINVAL);
            }
            Some(event)
        };
        let mut watches = self.watches.lock();
        watches.retain(|watch| watch.file.strong_count() != 0);
        let existing = watches
            .iter()
            .position(|watch| watch.fd == fd && watch.file.ptr_eq(&target));
        let Some(EpollEvent { events, data, .. }) = event else {
            watches.remove(existing.ok_or(Errno::ENOENT)?);
            return Ok(());
        };
        let watch = Watch {
            fd,
            file: target,
            events,
            data,
            enabled: true,
            edge_reported: false,
            last_events: 0,
            last_in_gen: 0,
            last_out_gen: 0,
        };
        match op {
            EPOLL_CTL_ADD if existing.is_some() => Err(Errno::EEXIST),
            EPOLL_CTL_ADD if watches.len() >= MAX_WATCHES => Err(Errno::ENOSPC),
            EPOLL_CTL_ADD => {
                watches.push_back(watch);
                Ok(())
            }
            EPOLL_CTL_MOD => {
                watches[existing.ok_or(Errno::ENOENT)?] = watch;
                Ok(())
            }
            _ => Err(Errno::EINVAL),
        }
    }

    fn collect(
        &self, pointer: usize, max_events: usize, registrations: &mut PollRegistrations,
    ) -> SysResult<usize> {
        let token = current_user_token();
        let count = {
            let mut watches = self.watches.lock();
            watches.retain(|watch| watch.file.strong_count() != 0);
            watches.len()
        };
        let mut written = 0;
        for _ in 0..count {
            if written == max_events {
                break;
            }
            // The kernel lock serializes ctl with this scan. Release the watch list before
            // probing another I/O object or faulting in a userspace output page.
            let watch = self.watches.lock().front().unwrap().clone();
            let (active, in_gen, out_gen) = watch.probe(Some(registrations));
            let event = if watch.edge_ready(active, in_gen, out_gen) {
                let address = pointer + written * EVENT_SIZE;
                let buffer = match translated_byte_buffer(token, address as *const u8, EVENT_SIZE, MapPermission::W) {
                    Some(buffer) => UserBuffer::new(buffer),
                    None if written != 0 => break,
                    None => return Err(Errno::EFAULT),
                };
                Some((buffer, EpollEvent { events: active, data: watch.data, reserved: 0 }))
            } else {
                None
            };
            {
                let mut watches = self.watches.lock();
                let watch = watches.front_mut().unwrap();
                if watch.events & EPOLLET != 0 && (active == 0 || event.is_some()) {
                    watch.edge_reported = active != 0;
                    watch.last_events = active;
                    watch.last_in_gen = in_gen;
                    watch.last_out_gen = out_gen;
                }
                if event.is_some() && watch.events & EPOLLONESHOT != 0 {
                    watch.enabled = false;
                }
                watches.rotate_left(1);
            }
            if let Some((buffer, event)) = event {
                buffer.copy_from(abi_bytes(&event));
                written += 1;
            }
        }
        Ok(written)
    }
}

impl hx_sync::Pollable for Epoll {
    fn poll(
        &self,
        _events: hx_sync::PollEvents,
        _waiter: Option<(&Arc<dyn hx_sync::WakeCallback>, &mut alloc::vec::Vec<hx_sync::WaitToken>)>,
    ) -> hx_sync::PollEvents {
        let watches = self.watches.lock().clone();
        if watches.iter().any(|watch| watch.ready() != 0) {
            hx_sync::PollEvents::IN
        } else {
            hx_sync::PollEvents::empty()
        }
    }
}

impl OpenFile for Epoll {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn flags(&self) -> OpenFlags {
        OpenFlags::empty()
    }
    fn readable(&self) -> bool {
        false
    }
    fn writable(&self) -> bool {
        false
    }
    fn pollable(&self) -> Option<&dyn hx_sync::Pollable> {
        Some(self)
    }
    fn read(&self, _: &mut [u8]) -> SysResult<usize> {
        Err(Errno::EINVAL)
    }
    fn write(&self, _: &[u8]) -> SysResult<usize> {
        Err(Errno::EINVAL)
    }
}

pub(super) fn create([flags, ..]: [usize; 6]) -> SysResult {
    if flags & !EPOLL_CLOEXEC != 0 {
        return Err(Errno::EINVAL);
    }
    let epoll = Arc::new(Epoll {
        watches: IrqSpinLock::new_leveled(VecDeque::new(), 5, "Epoll watches"),
    });
    install(epoll, flags != 0)
}

pub(super) fn ctl([epfd, op, fd, pointer, ..]: [usize; 6]) -> SysResult {
    (|| {
        let epoll = file_by_fd(epfd)?;
        let target = file_by_fd(fd)?;
        epoll
            .as_any()
            .downcast_ref::<Epoll>()
            .ok_or(Errno::EINVAL)?
            .ctl(op, fd, target, pointer)
    })()
    .map(|_| 0)
}

pub(super) fn wait(
    [fd, pointer, max, timeout, mask, mask_size]: [usize; 6],
    timespec: bool,
) -> SysResult {
    let result = (|| {
        if max == 0 || max > i32::MAX as usize / EVENT_SIZE {
            return Err(Errno::EINVAL);
        }
        if pointer == 0 || pointer.checked_add(max * EVENT_SIZE).is_none() {
            return Err(Errno::EFAULT);
        }
        let deadline = if timespec {
            poll_deadline(timeout)?
        } else {
            let millis = timeout as i32;
            (millis >= 0).then(|| {
                crate::timer::get_time_ns()
                    .saturating_add((millis as usize).saturating_mul(1_000_000))
            })
        };
        with_io_file(file_by_fd(fd)?, |file| {
            let epoll = file.as_any().downcast_ref::<Epoll>().ok_or(Errno::EINVAL)?;
            super::signal::with_signal_mask(mask, mask_size, || {
                poll_wait(deadline, |registrations| epoll.collect(pointer, max, registrations))
            })
        })
    })();
    result
}
