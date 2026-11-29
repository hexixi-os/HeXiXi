use core::mem::{align_of, size_of};
use hx_abi::{
    EpollEvent, Flock, ITimerSpec, IoVec, PollFd, Rusage, SignalAction, Stat, StatFs, Statx,
    SysInfo, UtsName,
};

macro_rules! assert_layout {
    ($ty:ty, $size:literal, $align:literal, $($field:ident => $offset:literal),+ $(,)?) => {{
        assert_eq!(size_of::<$ty>(), $size);
        assert_eq!(align_of::<$ty>(), $align);
        let value = <$ty>::default();
        let base = &value as *const $ty as usize;
        $(assert_eq!(&value.$field as *const _ as usize - base, $offset);)+
    }};
}

#[test]
fn filesystem_structs_match_linux_lp64_offsets() {
    assert_layout!(Stat, 128, 8, st_ino => 8, st_rdev => 32, st_size => 48,
        st_blocks => 64, st_atime => 72, st_mtime => 88, st_ctime => 104);
    assert_layout!(Statx, 256, 8, stx_mode => 28, stx_ino => 32, stx_atime => 64,
        stx_btime => 80, stx_ctime => 96, stx_mtime => 112, stx_dev_major => 136);
    assert_layout!(StatFs, 120, 8, f_fsid => 56, f_namelen => 64, f_flags => 80);
    assert_layout!(IoVec, 16, 8, iov_base => 0, iov_len => 8);
    assert_layout!(PollFd, 8, 4, fd => 0, events => 4, revents => 6);
    assert_layout!(EpollEvent, 16, 8, events => 0, data => 8);
    assert_layout!(Flock, 32, 8, l_type => 0, l_whence => 2, l_start => 8,
        l_len => 16, l_pid => 24);
}

#[test]
fn process_structs_match_linux_lp64_offsets() {
    assert_layout!(ITimerSpec, 32, 8, it_interval => 0, it_value => 16);
    assert_layout!(UtsName, 390, 1, nodename => 65, release => 130,
        version => 195, machine => 260, domainname => 325);
    assert_layout!(SysInfo, 112, 8, totalram => 32, procs => 80,
        totalhigh => 88, mem_unit => 104);
    assert_layout!(Rusage, 144, 8, ru_stime => 16, ru_maxrss => 32, ru_nivcsw => 136);
    assert_layout!(SignalAction, 24, 8, handler => 0, flags => 8, mask => 16);
}
