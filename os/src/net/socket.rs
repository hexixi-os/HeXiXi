use super::{Network, ANY, CLOSE_TIMEOUT_MS, HANDSHAKE_TIMEOUT_MS, NETWORK};
use crate::mm::UserBuffer;
use crate::sync::IrqSpinLock;
use crate::{task, timer};
use alloc::{sync::Arc, vec::Vec};
use hx_abi::{Errno, OpenFlags, SysResult};
use hx_vfs_core::{FileType, InodeMeta, IoBuffering, OpenFile};
use smoltcp::{
    iface::SocketHandle,
    socket::{TcpSocket, TcpState},
    wire::IpEndpoint,
    Error,
};

pub(crate) const MSG_PEEK: usize = 0x2;
pub(crate) const MSG_TRUNC: usize = 0x20;
pub(crate) const MSG_DONTWAIT: usize = 0x40;
const MAX_BACKLOG: usize = 8;
const MAX_UDP_PAYLOAD: usize = 1472;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Tcp,
    Udp,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Fresh,
    Listening,
    Connecting(usize),
    Connected,
    Reset,
    Failed(Errno),
}

struct State {
    handle: SocketHandle,
    listeners: Vec<SocketHandle>,
    bound: Option<IpEndpoint>,
    local: Option<IpEndpoint>,
    peer: Option<IpEndpoint>,
    phase: Phase,
    pending_error: Option<Errno>,
    nonblock: bool,
    read_shutdown: bool,
    write_shutdown: bool,
    no_delay: bool,
    reuse_addr: bool,
    keepalive: bool,
    send_limit: usize,
    receive_limit: usize,
    receive_timeout: Option<usize>,
    send_timeout: Option<usize>,
}

pub struct SocketFile {
    kind: Kind,
    state: IrqSpinLock<State>,
}

pub(super) enum SocketInput<'a> {
    User(&'a UserBuffer),
    Kernel(&'a [u8]),
}

impl SocketInput<'_> {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::User(buffer) => buffer.len(),
            Self::Kernel(buffer) => buffer.len(),
        }
    }

    pub(super) fn for_each_prefix(&self, mut count: usize, mut consume: impl FnMut(&[u8])) {
        match self {
            Self::User(buffer) => {
                let mut scratch = Vec::new();
                for part in &buffer.buffers {
                    if count == 0 {
                        break;
                    }
                    part.read_with(&mut scratch, |bytes| {
                        let take = count.min(bytes.len());
                        consume(&bytes[..take]);
                        count -= take;
                    });
                }
            }
            Self::Kernel(buffer) => consume(&buffer[..count]),
        }
    }

    pub(super) fn copy_to(&self, target: &mut [u8]) {
        let mut offset = 0;
        self.for_each_prefix(target.len(), |bytes| {
            let end = offset + bytes.len();
            target[offset..end].copy_from_slice(bytes);
            offset = end;
        });
    }
}

pub(super) enum SocketOutput<'a> {
    User(&'a UserBuffer),
    Kernel(&'a mut [u8]),
}

impl SocketOutput<'_> {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::User(buffer) => buffer.len(),
            Self::Kernel(buffer) => buffer.len(),
        }
    }

    pub(super) fn copy_from(&mut self, data: &[u8]) {
        self.copy_from_two(data, &[]);
    }

    pub(super) fn copy_from_two(&mut self, first: &[u8], second: &[u8]) {
        match self {
            Self::User(buffer) => buffer.copy_from_two(first, second),
            Self::Kernel(buffer) => {
                let (head, tail) = buffer[..first.len() + second.len()].split_at_mut(first.len());
                head.copy_from_slice(first);
                tail.copy_from_slice(second);
            }
        }
    }
}

fn endpoint(port: u16) -> IpEndpoint {
    IpEndpoint::new(ANY, port)
}

pub(crate) fn wait_for_io() -> SysResult<()> {
    wait_for_io_until(None)
}

pub(crate) fn wait_for_io_until(deadline_ns: Option<usize>) -> SysResult<()> {
    let deadline = io_wait_deadline(deadline_ns);
    match crate::sync::wait_for_event(task::poll_waiters().clone(), deadline) {
        Err(Errno::ETIMEDOUT) => Ok(()),
        result => result,
    }
}

pub(crate) fn io_wait_deadline(deadline_ns: Option<usize>) -> Option<usize> {
    if super::has_active_sockets() {
        let poll = timer::get_time_ms().saturating_add(1).saturating_mul(1_000_000);
        Some(deadline_ns.map_or(poll, |end| end.min(poll)))
    } else {
        deadline_ns
    }
}

impl State {
    fn new(handle: SocketHandle, nonblock: bool) -> Self {
        Self {
            handle,
            nonblock,
            listeners: Vec::new(),
            bound: None,
            local: None,
            peer: None,
            phase: Phase::Fresh,
            pending_error: None,
            read_shutdown: false,
            write_shutdown: false,
            no_delay: false,
            reuse_addr: false,
            keepalive: false,
            send_limit: super::TCP_BUFFER,
            receive_limit: super::TCP_BUFFER,
            receive_timeout: None,
            send_timeout: None,
        }
    }

    fn refresh_tcp(&mut self, net: &mut Network) {
        let socket = net.iface.get_socket::<TcpSocket>(self.handle);
        if let Phase::Connecting(deadline) = self.phase {
            let error = match socket.state() {
                TcpState::Established | TcpState::CloseWait => {
                    self.phase = Phase::Connected;
                    net.tcp_receive
                        .insert(self.handle, super::TcpReceive::default());
                    net.preserve_tcp_receive();
                    return;
                }
                TcpState::Closed => Errno::ECONNREFUSED, // ECONNREFUSED
                _ if timer::get_time_ms() >= deadline => {
                    socket.abort();
                    Errno::ETIMEDOUT
                }
                _ => return,
            };
            self.pending_error = Some(error);
            self.phase = Phase::Failed(error);
        } else if self.phase == Phase::Connected
            && socket.state() == TcpState::Closed
            && !net.tcp_receive[&self.handle].fin
        {
            self.phase = Phase::Reset;
            self.pending_error = Some(Errno::ECONNRESET); // ECONNRESET
        }
    }

    fn bind(&mut self, net: &mut Network, kind: Kind, local: IpEndpoint) -> SysResult<()> {
        if self.bound.is_some() || self.phase != Phase::Fresh {
            return Err(Errno::EINVAL);
        }
        let local = if kind == Kind::Tcp {
            net.reserve(kind, local)?
        } else {
            net.bind_udp(self.handle, local, self.reuse_addr)?
        };
        if kind == Kind::Udp {
            net.udp_receive_limit(local, self.handle, self.receive_limit);
        }
        self.bound = Some(local);
        Ok(())
    }

    fn ready_listener(&self, net: &mut Network) -> Option<SocketHandle> {
        core::iter::once(self.handle)
            .chain(self.listeners.iter().copied())
            .find(|&handle| {
                matches!(
                    net.iface.get_socket::<TcpSocket>(handle).state(),
                    TcpState::Established | TcpState::CloseWait
                )
            })
    }
}

impl SocketFile {
    pub(crate) fn new(kind: Kind, nonblock: bool) -> SysResult<Arc<Self>> {
        let mut network = NETWORK.lock();
        let net = network.as_mut().ok_or(Errno::ENETDOWN)?;
        net.poll();
        Ok(Self::from_state(
            kind,
            State::new(
                net.allocate(kind, super::TCP_BUFFER, super::TCP_BUFFER)?,
                nonblock,
            ),
        ))
    }

    fn from_state(kind: Kind, state: State) -> Arc<Self> {
        Arc::new(Self {
            kind,
            state: IrqSpinLock::new_leveled(state, 5, "INET socket"),
        })
    }

    fn with_state<T>(&self, operation: impl FnOnce(&mut Network, &mut State) -> T) -> T {
        let mut network = NETWORK.lock();
        let net = network.as_mut().unwrap();
        net.poll();
        let mut state = self.state.lock();
        if self.kind == Kind::Tcp {
            state.refresh_tcp(net);
        }
        operation(net, &mut state)
    }

    fn wait<T>(
        &self,
        flags: usize,
        receiving: bool,
        mut operation: impl FnMut(&mut Network, &mut State) -> SysResult<T>,
    ) -> SysResult<T> {
        let deadline = {
            let state = self.state.lock();
            let timeout = if receiving {
                state.receive_timeout
            } else {
                state.send_timeout
            };
            timeout.map(|duration| timer::get_time_ns().saturating_add(duration))
        };
        loop {
            let (result, nonblock) =
                self.with_state(|net, state| (operation(net, state), state.nonblock));
            if !matches!(result, Err(Errno::EAGAIN))
                || nonblock
                || flags & MSG_DONTWAIT != 0
                || deadline.map_or(false, |end| timer::get_time_ns() >= end)
            {
                return result;
            }
            wait_for_io()?;
        }
    }

    pub(crate) fn bind(&self, local: IpEndpoint) -> SysResult<()> {
        self.with_state(|net, state| state.bind(net, self.kind, local))
    }

    pub(crate) fn listen(&self, backlog: i32) -> SysResult<()> {
        if self.kind != Kind::Tcp {
            return Err(Errno::EOPNOTSUPP);
        }
        self.with_state(|net, state| {
            if !matches!(state.phase, Phase::Fresh | Phase::Listening) {
                return Err(Errno::EINVAL);
            }
            if state.bound.is_none() {
                state.bind(net, Kind::Tcp, endpoint(0))?;
            }
            let local = state.bound.unwrap();
            if state.phase != Phase::Listening {
                net.listen(state.handle, local).map_err(|_| Errno::EINVAL)?;
                state.phase = Phase::Listening;
            }
            while state.listeners.len() + 1 < backlog.clamp(1, MAX_BACKLOG as i32) as usize {
                let handle = match net.allocate(Kind::Tcp, state.receive_limit, state.send_limit) {
                    Ok(handle) => handle,
                    Err(_) => break,
                };
                net.listen(handle, local).unwrap();
                state.listeners.push(handle);
            }
            Ok(())
        })
    }

    pub(crate) fn accept(
        &self,
        nonblock: bool,
        have_fd: impl Fn() -> bool,
    ) -> SysResult<(Arc<Self>, IpEndpoint)> {
        self.wait(0, true, |net, state| {
            if self.kind != Kind::Tcp {
                return Err(Errno::EOPNOTSUPP);
            }
            if state.phase != Phase::Listening {
                return Err(Errno::EINVAL);
            }
            let handle = state.ready_listener(net).ok_or(Errno::EAGAIN)?;
            if !have_fd() {
                return Err(Errno::EMFILE);
            }
            let replacement = net.allocate(Kind::Tcp, state.receive_limit, state.send_limit)?;
            net.listen(replacement, state.bound.unwrap()).unwrap();
            net.tcp_listeners.remove(&handle);
            if handle == state.handle {
                state.handle = replacement;
            } else {
                *state
                    .listeners
                    .iter_mut()
                    .find(|slot| **slot == handle)
                    .unwrap() = replacement;
            }
            let socket = net.iface.get_socket::<TcpSocket>(handle);
            let keepalive = state
                .keepalive
                .then(|| smoltcp::time::Duration::from_secs(7200));
            socket.set_keep_alive(keepalive);
            socket.set_timeout(None);
            socket.set_nagle_enabled(!state.no_delay);
            let peer = socket.remote_endpoint();
            let mut accepted = State::new(handle, nonblock);
            accepted.phase = Phase::Connected;
            accepted.peer = Some(peer);
            accepted.local = Some(socket.local_endpoint());
            accepted.no_delay = state.no_delay;
            accepted.keepalive = state.keepalive;
            accepted.send_limit = state.send_limit;
            accepted.receive_limit = state.receive_limit;
            accepted.send_timeout = state.send_timeout;
            accepted.receive_timeout = state.receive_timeout;
            net.tcp_receive.insert(handle, super::TcpReceive::default());
            net.preserve_tcp_receive();
            Ok((Self::from_state(Kind::Tcp, accepted), peer))
        })
    }

    pub(crate) fn connect(&self, mut peer: IpEndpoint) -> SysResult<()> {
        let connect_started = self.with_state(|net, state| {
            if peer.addr.is_unspecified() {
                peer.addr = super::LOOPBACK.into();
            }
            if peer.port == 0 {
                return Err(Errno::EINVAL);
            }
            let source = net.source_for(peer.addr)?;
            if self.kind == Kind::Udp {
                if state.bound.is_none() {
                    state.bind(net, Kind::Udp, endpoint(0))?;
                }
                let bound = state.bound.unwrap();
                if bound.addr == super::LOOPBACK.into() && source != bound.addr {
                    return Err(Errno::ENETUNREACH);
                }
                state.local = Some(IpEndpoint::new(
                    if bound.addr.is_unspecified() {
                        source
                    } else {
                        bound.addr
                    },
                    bound.port,
                ));
                state.peer = Some(peer);
                net.connect_udp(bound, state.handle, peer);
                return Ok(false);
            }
            match state.phase {
                Phase::Connected | Phase::Reset => return Err(Errno::EISCONN),
                Phase::Connecting(_) => return Err(Errno::EALREADY),
                Phase::Listening => return Err(Errno::EINVAL),
                Phase::Fresh | Phase::Failed(_) => {}
            }
            if state.bound.is_none() {
                state.bind(net, Kind::Tcp, IpEndpoint::new(source, 0))?;
            }
            let mut local = state.bound.unwrap();
            if local.addr.is_unspecified() {
                local.addr = source;
            }
            if local.addr == super::LOOPBACK.into() && local.addr != source {
                return Err(Errno::ENETUNREACH);
            }
            let (socket, context) = net.iface.get_socket_and_context::<TcpSocket>(state.handle);
            socket.connect(context, peer, local).map_err(|_| Errno::EINVAL)?;
            socket.set_keep_alive(
                state
                    .keepalive
                    .then(|| smoltcp::time::Duration::from_secs(7200)),
            );
            socket.set_nagle_enabled(!state.no_delay);
            state.local = Some(local);
            state.peer = Some(peer);
            state.pending_error = None;
            state.phase =
                Phase::Connecting(timer::get_time_ms().saturating_add(HANDSHAKE_TIMEOUT_MS));
            net.poll();
            if state.nonblock {
                return Err(Errno::EINPROGRESS);
            } // EINPROGRESS
            Ok(true)
        })?;
        if connect_started {
            self.wait(0, false, |_net, state| match state.phase {
                Phase::Connected => Ok(()),
                Phase::Failed(error) => Err(error),
                _ => Err(Errno::EAGAIN),
            })
        } else {
            Ok(())
        }
    }

    pub(crate) fn local(&self) -> IpEndpoint {
        self.with_state(|_net, state| state.local.or(state.bound).unwrap_or(endpoint(0)))
    }

    pub(crate) fn peer(&self) -> SysResult<IpEndpoint> {
        self.with_state(|_net, state| {
            if self.kind == Kind::Udp || state.phase == Phase::Connected {
                state.peer.ok_or(Errno::ENOTCONN)
            } else {
                Err(Errno::ENOTCONN)
            }
        })
    }

    pub(crate) fn shutdown(&self, how: usize) -> SysResult<()> {
        if how > 2 {
            return Err(Errno::EINVAL);
        }
        self.with_state(|net, state| {
            if state.peer.is_none() || (self.kind == Kind::Tcp && state.phase != Phase::Connected) {
                return Err(Errno::ENOTCONN);
            }
            if how != 1 {
                state.read_shutdown = true;
            }
            if how != 0 {
                state.write_shutdown = true;
                if self.kind == Kind::Tcp {
                    net.iface.get_socket::<TcpSocket>(state.handle).close();
                }
            }
            net.poll();
            Ok(())
        })
    }

    pub(crate) fn send(
        &self,
        buffer: &UserBuffer,
        flags: usize,
        peer: Option<IpEndpoint>,
    ) -> SysResult<usize> {
        self.send_from(SocketInput::User(buffer), flags, peer)
    }

    fn send_from(
        &self,
        buffer: SocketInput<'_>,
        flags: usize,
        peer: Option<IpEndpoint>,
    ) -> SysResult<usize> {
        let size = buffer.len();
        self.wait(flags, false, |net, state| {
            if state.write_shutdown {
                return Err(Errno::EPIPE);
            }
            let count = match self.kind {
                Kind::Tcp => {
                    match state.phase {
                        Phase::Connecting(_) => return Err(Errno::EAGAIN),
                        Phase::Failed(error) => return Err(error),
                        Phase::Connected => {}
                        _ => return Err(Errno::EPIPE),
                    }
                    if peer.is_some() {
                        return Err(Errno::EISCONN);
                    }
                    let socket = net.iface.get_socket::<TcpSocket>(state.handle);
                    if !socket.may_send() {
                        return Err(Errno::EPIPE);
                    }
                    if size == 0 {
                        return Ok(0);
                    }
                    let free = state.send_limit.saturating_sub(socket.send_queue());
                    if !socket.can_send() || free == 0 {
                        return Err(Errno::EAGAIN);
                    }
                    socket
                        .send(|space| {
                            let count = size.min(space.len()).min(free);
                            buffer.copy_to(&mut space[..count]);
                            (count, count)
                        })
                        .map_err(|_| Errno::EPIPE)?
                }
                Kind::Udp => {
                    let peer = peer.or(state.peer).ok_or(Errno::EDESTADDRREQ)?;
                    if peer.port == 0 || peer.addr.is_unspecified() {
                        return Err(Errno::EINVAL);
                    }
                    if size > MAX_UDP_PAYLOAD {
                        return Err(Errno::EMSGSIZE);
                    }
                    let source = net.source_for(peer.addr)?;
                    if state.bound.is_none() {
                        state.bind(net, Kind::Udp, endpoint(0))?;
                    }
                    let local = state.bound.unwrap();
                    if local.addr == super::LOOPBACK.into() && source != local.addr {
                        return Err(Errno::ENETUNREACH);
                    }
                    net.enqueue_datagram(
                        local,
                        state.handle,
                        peer,
                        size,
                        state.send_limit,
                        |data| buffer.copy_to(data),
                    )?;
                    size
                }
            };
            net.poll();
            Ok(count)
        })
    }

    pub(crate) fn receive(
        &self,
        buffer: &UserBuffer,
        flags: usize,
    ) -> SysResult<(usize, Option<IpEndpoint>)> {
        self.receive_into(SocketOutput::User(buffer), flags)
    }

    fn receive_into(
        &self,
        mut buffer: SocketOutput<'_>,
        flags: usize,
    ) -> SysResult<(usize, Option<IpEndpoint>)> {
        let size = buffer.len();
        self.wait(flags, true, |net, state| {
            if state.read_shutdown {
                return Ok((0, state.peer));
            }
            let result = match self.kind {
                Kind::Tcp => {
                    match state.phase {
                        Phase::Connecting(_) => return Err(Errno::EAGAIN),
                        Phase::Failed(error) => return Err(error),
                        Phase::Connected | Phase::Reset => {}
                        _ => return Err(Errno::ENOTCONN),
                    }
                    if size == 0 {
                        return Ok((0, state.peer));
                    }
                    let receive = net.tcp_receive.get_mut(&state.handle).unwrap();
                    let tail = &receive.bytes[receive.offset..];
                    if !tail.is_empty() {
                        let count = size.min(tail.len());
                        buffer.copy_from(&tail[..count]);
                        if flags & MSG_PEEK == 0 {
                            receive.offset += count;
                        }
                        return Ok((count, state.peer));
                    }
                    let socket = net.iface.get_socket::<TcpSocket>(state.handle);
                    if !socket.can_recv() && (receive.fin || state.phase == Phase::Reset) {
                        let error = state.pending_error.take();
                        return error.map_or_else(|| Ok((0, state.peer)), Err);
                    }
                    let read = if flags & MSG_PEEK != 0 {
                        socket.peek(size).map(|data| {
                            buffer.copy_from(data);
                            data.len()
                        })
                    } else {
                        socket.recv(|data| {
                            let count = data.len().min(size);
                            buffer.copy_from(&data[..count]);
                            (count, count)
                        })
                    };
                    let count = match read {
                        Ok(0) => return Err(Errno::EAGAIN),
                        Ok(count) => count,
                        Err(Error::Finished) => 0,
                        Err(_) => return Err(Errno::ECONNRESET),
                    };
                    (count, state.peer)
                }
                Kind::Udp => {
                    let local = state.bound.ok_or(Errno::EAGAIN)?;
                    net.receive_datagram(
                        local,
                        state.handle,
                        flags & MSG_PEEK != 0,
                        |data, peer| {
                            let count = data.len().min(size);
                            buffer.copy_from(&data[..count]);
                            (
                                if flags & MSG_TRUNC != 0 {
                                    data.len()
                                } else {
                                    count
                                },
                                Some(peer),
                            )
                        },
                    )
                    .ok_or(Errno::EAGAIN)?
                }
            };
            net.poll();
            Ok(result)
        })
    }

    pub(crate) fn set_option(&self, level: usize, option: usize, value: i32) -> SysResult<()> {
        self.with_state(|net, state| match (level, option) {
            (1, 2) => {
                // SO_REUSEADDR
                state.reuse_addr = value != 0;
                if self.kind == Kind::Udp {
                    if let Some(local) = state.bound {
                        net.reuse_udp(local, state.handle, state.reuse_addr);
                    }
                }
                Ok(())
            }
            (1, 7 | 8) => {
                // SO_SNDBUF, SO_RCVBUF
                let cap = if self.kind == Kind::Tcp {
                    super::TCP_BUFFER
                } else {
                    super::UDP_BUFFER
                };
                let limit = (value.max(0) as usize).saturating_mul(2).clamp(4096, cap);
                match (self.kind, option, state.phase) {
                    (Kind::Tcp, _, Phase::Fresh) => {
                        if option == 7 {
                            state.send_limit = limit;
                        } else {
                            state.receive_limit = limit;
                        }
                        *net.iface.get_socket::<TcpSocket>(state.handle) =
                            super::tcp_socket(state.receive_limit, state.send_limit);
                    }
                    (Kind::Tcp, 7, _) => {
                        let capacity = net
                            .iface
                            .get_socket::<TcpSocket>(state.handle)
                            .send_capacity();
                        state.send_limit = limit.min(capacity);
                    }
                    (Kind::Udp, 8, _) => {
                        state.receive_limit = limit;
                        if let Some(local) = state.bound {
                            net.udp_receive_limit(local, state.handle, limit);
                        }
                    }
                    (Kind::Tcp, 8, _) if limit == state.receive_limit => {}
                    (Kind::Udp, 7, _) => state.send_limit = limit,
                    _ => return Err(Errno::EOPNOTSUPP), // These resident rings have fixed sizes.
                }
                Ok(())
            }
            (1, 9) if self.kind == Kind::Tcp => {
                // SO_KEEPALIVE
                state.keepalive = value != 0;
                let keepalive = state
                    .keepalive
                    .then(|| smoltcp::time::Duration::from_secs(7200));
                net.iface
                    .get_socket::<TcpSocket>(state.handle)
                    .set_keep_alive(keepalive);
                Ok(())
            }
            (6, 1) if self.kind == Kind::Tcp => {
                // TCP_NODELAY
                state.no_delay = value != 0;
                net.iface
                    .get_socket::<TcpSocket>(state.handle)
                    .set_nagle_enabled(!state.no_delay);
                Ok(())
            }
            _ => Err(Errno::ENOPROTOOPT),
        })
    }

    pub(crate) fn set_io_timeout(&self, receive: bool, value: Option<usize>) {
        let mut state = self.state.lock();
        if receive {
            state.receive_timeout = value;
        } else {
            state.send_timeout = value;
        }
    }

    pub(crate) fn io_timeout(&self, receive: bool) -> usize {
        let state = self.state.lock();
        if receive {
            state.receive_timeout
        } else {
            state.send_timeout
        }
        .unwrap_or(0)
    }

    pub(crate) fn get_option(&self, level: usize, option: usize) -> SysResult<i32> {
        self.with_state(|_net, state| match (level, option) {
            (1, 2) => Ok(state.reuse_addr as i32),
            (1, 3) => Ok(if self.kind == Kind::Tcp { 1 } else { 2 }), // SO_TYPE
            (1, 4) => Ok(state.pending_error.take().map_or(0, Errno::code)), // SO_ERROR
            (1, 7) => Ok(state.send_limit as i32),
            (1, 8) => Ok(state.receive_limit as i32),
            (1, 9) if self.kind == Kind::Tcp => Ok(state.keepalive as i32),
            (1, 30) => Ok((state.phase == Phase::Listening) as i32), // SO_ACCEPTCONN
            (1, 38) => Ok(if self.kind == Kind::Tcp { 6 } else { 17 }), // SO_PROTOCOL
            (1, 39) => Ok(2),                                        // SO_DOMAIN
            (6, 1) if self.kind == Kind::Tcp => Ok(state.no_delay as i32),
            (6, 2) if self.kind == Kind::Tcp => Ok(1460), // TCP_MAXSEG for Ethernet IPv4
            _ => Err(Errno::ENOPROTOOPT),
        })
    }

    pub(crate) fn tcp_info(&self) -> SysResult<[u8; 232]> {
        if self.kind != Kind::Tcp {
            return Err(Errno::ENOPROTOOPT); // ENOPROTOOPT
        }
        self.with_state(|net, state| {
            let linux_state = match state.phase {
                Phase::Listening => 10u8, // TCP_LISTEN
                Phase::Fresh => 7u8,      // TCP_CLOSE
                Phase::Connecting(_) => 2u8, // TCP_SYN_SENT
                Phase::Failed(_) | Phase::Reset => 7u8, // TCP_CLOSE
                Phase::Connected => match net.iface.get_socket::<TcpSocket>(state.handle).state() {
                    TcpState::Established => 1,
                    TcpState::SynSent => 2,
                    TcpState::SynReceived => 3,
                    TcpState::FinWait1 => 4,
                    TcpState::FinWait2 => 5,
                    TcpState::TimeWait => 6,
                    TcpState::Closed => 7,
                    TcpState::CloseWait => 8,
                    TcpState::LastAck => 9,
                    TcpState::Listen => 10,
                    TcpState::Closing => 11,
                },
            };
            let mut info = [0u8; 232];
            info[0] = linux_state;
            info[5] = 0x07; // TCPI_OPT_TIMESTAMPS | TCPI_OPT_SACK | TCPI_OPT_WSCALE
            info[8..12].copy_from_slice(&200_000u32.to_ne_bytes()); // tcpi_rto (us)
            info[12..16].copy_from_slice(&40_000u32.to_ne_bytes()); // tcpi_ato (us)
            info[16..20].copy_from_slice(&1460u32.to_ne_bytes());   // tcpi_snd_mss
            info[20..24].copy_from_slice(&1460u32.to_ne_bytes());   // tcpi_rcv_mss
            info[60..64].copy_from_slice(&1500u32.to_ne_bytes());   // tcpi_pmtu
            info[64..68].copy_from_slice(&(state.receive_limit as u32).to_ne_bytes()); // tcpi_rcv_ssthresh
            info[68..72].copy_from_slice(&1_000u32.to_ne_bytes());  // tcpi_rtt (us)
            info[72..76].copy_from_slice(&500u32.to_ne_bytes());    // tcpi_rttvar (us)
            info[76..80].copy_from_slice(&0x7fff_ffffu32.to_ne_bytes()); // tcpi_snd_ssthresh
            info[80..84].copy_from_slice(&10u32.to_ne_bytes());     // tcpi_snd_cwnd
            info[84..88].copy_from_slice(&1460u32.to_ne_bytes());   // tcpi_advmss
            info[88..92].copy_from_slice(&3u32.to_ne_bytes());      // tcpi_reordering
            info[96..100].copy_from_slice(&(state.receive_limit as u32).to_ne_bytes()); // tcpi_rcv_space
            Ok(info)
        })
    }
}

impl Drop for SocketFile {
    fn drop(&mut self) {
        let mut network = NETWORK.lock();
        let net = network.as_mut().unwrap();
        let mut state = self.state.lock();
        let reservation = state.bound.take();
        if self.kind == Kind::Udp {
            match reservation {
                Some(local) => net.unbind_udp(state.handle, local),
                None => net.remove(state.handle),
            }
            return;
        }
        let graceful = if self.kind == Kind::Tcp && state.phase == Phase::Connected {
            let socket = net.iface.get_socket::<TcpSocket>(state.handle);
            socket.close();
            socket.is_open()
        } else {
            false
        };
        net.tcp_receive.remove(&state.handle);
        if graceful {
            net.closing.push((
                state.handle,
                timer::get_time_ms().saturating_add(CLOSE_TIMEOUT_MS),
                reservation,
            ));
        } else {
            net.remove(state.handle);
            if let Some(local) = reservation {
                net.unreserve(self.kind, local);
            }
        }
        for handle in state.listeners.drain(..) {
            net.remove(handle);
        }
        net.poll();
    }
}

impl hx_sync::Pollable for SocketFile {
    fn poll(
        &self,
        events: hx_sync::PollEvents,
        _waiter: Option<(
            &alloc::sync::Arc<dyn hx_sync::WakeCallback>,
            &mut alloc::vec::Vec<hx_sync::WaitToken>,
        )>,
    ) -> hx_sync::PollEvents {
        let raw = self.poll_events_raw();
        let ready = hx_sync::PollEvents::from_bits_truncate(raw as u32);
        let mask = events
            | hx_sync::PollEvents::ERR
            | hx_sync::PollEvents::HUP
            | hx_sync::PollEvents::NVAL;
        ready & mask
    }

    fn poll_generations(&self) -> (u64, u64) {
        self.poll_generations_raw()
    }
}

impl OpenFile for SocketFile {
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn pollable(&self) -> Option<&dyn hx_sync::Pollable> {
        Some(self)
    }
    fn read(&self, buffer: &mut [u8]) -> SysResult<usize> {
        self.receive_into(SocketOutput::Kernel(buffer), 0)
            .map(|(count, _)| count)
    }

    fn write(&self, buffer: &[u8]) -> SysResult<usize> {
        let result = self.send_from(SocketInput::Kernel(buffer), 0, None);
        if result == Err(Errno::EPIPE) {
            crate::syscall::signal::queue_current(13);
        }
        result
    }

    fn metadata(&self) -> SysResult<InodeMeta> {
        Ok(InodeMeta::new(0, 0, FileType::Socket, 0o777))
    }

    fn io_buffering(&self) -> IoBuffering {
        match self.kind {
            Kind::Tcp => IoBuffering::Buffered,
            Kind::Udp => IoBuffering::Packet,
        }
    }

    fn flags(&self) -> OpenFlags {
        if self.state.lock().nonblock {
            OpenFlags::RDWR | OpenFlags::NONBLOCK
        } else {
            OpenFlags::RDWR
        }
    }

    fn set_flags(&self, flags: OpenFlags) -> SysResult<()> {
        self.state.lock().nonblock = flags.contains(OpenFlags::NONBLOCK);
        Ok(())
    }
}

impl SocketFile {
    fn poll_events_raw(&self) -> u16 {
        const IN: u16 = 1;
        const OUT: u16 = 4;
        const ERR: u16 = 8;
        const HUP: u16 = 16;
        const RDHUP: u16 = 0x2000;
        self.with_state(|net, state| match self.kind {
            Kind::Tcp => match state.phase {
                Phase::Fresh | Phase::Connecting(_) => 0,
                Phase::Listening => {
                    if state.ready_listener(net).is_some() {
                        IN
                    } else {
                        0
                    }
                }
                Phase::Failed(_) | Phase::Reset => {
                    IN | OUT | HUP | if state.pending_error.is_some() { ERR } else { 0 }
                }
                Phase::Connected => {
                    let socket = net.iface.get_socket::<TcpSocket>(state.handle);
                    let rx_closed = state.read_shutdown || net.tcp_receive[&state.handle].fin;
                    (if rx_closed {
                        IN | RDHUP
                    } else if socket.can_recv() {
                        IN
                    } else {
                        0
                    }) | (if (socket.can_send() && socket.send_queue() < state.send_limit)
                        || state.write_shutdown
                    {
                        OUT
                    } else {
                        0
                    }) | (if rx_closed && !socket.may_send() {
                        HUP
                    } else {
                        0
                    })
                }
            },
            Kind::Udp => {
                let ready = state
                    .bound
                    .map_or(false, |local| net.udp_ready(local, state.handle));
                let writable = state.bound.map_or(true, |local| {
                    net.udp_writable(local, state.handle, state.send_limit)
                });
                (if state.read_shutdown || ready { IN } else { 0 })
                    | (if writable { OUT } else { 0 })
            }
        })
    }

    fn poll_generations_raw(&self) -> (u64, u64) {
        self.with_state(|net, state| match self.kind {
            Kind::Tcp => match state.phase {
                Phase::Connected => net
                    .tcp_receive
                    .get(&state.handle)
                    .map_or((0, 0), |r| (r.in_gen, r.out_gen)),
                Phase::Listening => (net.listener_gen, 0),
                Phase::Failed(_) | Phase::Reset => (1, 1),
                Phase::Fresh | Phase::Connecting(_) => (0, 0),
            },
            Kind::Udp => state
                .bound
                .map_or((0, 0), |local| net.udp_generations(local, state.handle)),
        })
    }
}
