use crate::mm::{translated_byte_buffer, MapPermission, UserBuffer};
use core::{mem::size_of, slice};
use hx_abi::{
    EpollEvent, Errno, Flock, ITimerSpec, ITimerVal, IoVec, Rusage, SignalAction, Stat, StatFs,
    Statx, SysInfo, SysResult, Timespec, Timeval, UtsName,
};

/// A native-endian ABI value containing only initialized integer bytes.
///
/// # Safety
///
/// The type must accept all byte patterns and have no implicit padding.
pub(super) unsafe trait AbiValue: Copy + Default {}

macro_rules! abi_values {
    ($($ty:ty),+ $(,)?) => {$(unsafe impl AbiValue for $ty {})+};
}

abi_values!(
    EpollEvent, Flock, IoVec, ITimerSpec, ITimerVal, Rusage, SignalAction, Stat, StatFs, Statx,
    SysInfo, Timespec, Timeval, UtsName,
);

pub(super) fn read_abi<T: AbiValue>(token: usize, ptr: *const u8) -> SysResult<T> {
    let buffers = translated_byte_buffer(token, ptr, size_of::<T>(), MapPermission::R)
        .ok_or(Errno::EFAULT)?;
    let mut value = T::default();
    // AbiValue ensures all bytes may be overwritten by any user-provided value.
    let bytes = unsafe { slice::from_raw_parts_mut((&mut value as *mut T).cast(), size_of::<T>()) };
    UserBuffer::new(buffers).into_iter().copy_to_slice(bytes);
    Ok(value)
}

/// Copy a versioned input record, zero-extending older layouts.
pub(super) fn read_sized_abi<T: AbiValue>(token: usize, ptr: *const u8, size: usize) -> SysResult<T> {
    let buffers = translated_byte_buffer(token, ptr, size, MapPermission::R).ok_or(Errno::EFAULT)?;
    let mut input = UserBuffer::new(buffers).into_iter();
    let mut value = T::default();
    let bytes = unsafe { slice::from_raw_parts_mut((&mut value as *mut T).cast(), size_of::<T>()) };
    let copied = size.min(bytes.len());
    input.copy_to_slice(&mut bytes[..copied]);
    if input.any(|byte| byte.read() != 0) {
        return Err(Errno::E2BIG);
    }
    Ok(value)
}

pub(super) fn abi_bytes<T: AbiValue>(value: &T) -> &[u8] {
    // All bytes of an AbiValue are initialized, including explicit reserved fields.
    unsafe { slice::from_raw_parts((value as *const T).cast(), size_of::<T>()) }
}

pub(super) fn write_abi<T: AbiValue>(token: usize, ptr: *mut u8, value: &T) -> SysResult<()> {
    write_user_bytes(token, ptr, abi_bytes(value))
}

/// Short ABI copyout that waits for transient address-space contention before
/// committing its bytes. `translated_byte_buffer` uses a try-lock fault for
/// callers holding process locks; time getters hold none and can wait.
pub(super) fn write_abi_blocking<T: AbiValue>(ptr: *mut u8, value: &T) -> SysResult<()> {
    let process = crate::task::current_process();
    let bytes = abi_bytes(value);
    crate::mm::prepare_copyout(&process, &[(ptr as usize, bytes.len())])?;
    crate::mm::copyout_resident(&process, &[(ptr as usize, bytes)])
}

pub(super) fn write_user_bytes(token: usize, ptr: *mut u8, bytes: &[u8]) -> SysResult<()> {
    let buffers =
        translated_byte_buffer(token, ptr, bytes.len(), MapPermission::W).ok_or(Errno::EFAULT)?;
    UserBuffer::new(buffers).copy_from(bytes);
    Ok(())
}

/// Read a nonnegative timeout, saturating durations beyond the kernel clock range.
pub(super) fn read_timeout_ns(token: usize, ptr: *const u8) -> SysResult<u64> {
    let value = read_abi::<Timespec>(token, ptr)?;
    match value.to_nanos_checked() {
        Err(Errno::EOVERFLOW) => Ok(u64::MAX),
        result => result,
    }
}
