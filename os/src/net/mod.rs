mod device;
mod socket;
mod udp;
mod unix;

use hx_abi::Errno;
use hx_abi::SysResult;
pub use socket::SocketFile;
pub use unix::{UnixAddress, UnixKind, UnixSocket};
pub(crate) use socket::{io_wait_deadline, Kind, MSG_DONTWAIT, MSG_PEEK, MSG_TRUNC};
pub(crate) use unix::unix_unlink;

use crate::sync::IrqSpinLock;
use crate::timer;
use alloc::{collections::BTreeMap, sync::Arc, vec, vec::Vec};
use core::sync::atomic::{AtomicBool, Ordering};
use device::{EthernetDevice, GATEWAY, GUEST, LOOPBACK};
use hx_driver_core::IrqHandler;
use smoltcp::iface::{Interface, InterfaceBuilder, NeighborCache, Routes, SocketHandle};
use smoltcp::socket::{
    TcpSocket, TcpSocketBuffer, TcpState, UdpPacketMetadata, UdpSocket, UdpSocketBuffer,
};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{IpAddress, IpCidr, IpEndpoint, Ipv4Address};

pub(crate) const ANY: IpAddress = IpAddress::Ipv4(Ipv4Address([0; 4]));
const MAX_STACK_SOCKETS: usize = 128;
const TCP_BUFFER: usize = 32 * 1024;
const UDP_BUFFER: usize = 32 * 1024;
const FIRST_EPHEMERAL: u16 = 49152;
const CLOSE_TIMEOUT_MS: usize = 65_000;
const HANDSHAKE_TIMEOUT_MS: usize = 30_000;

static NETWORK: IrqSpinLock<Option<Network>> = IrqSpinLock::new_leveled(None, 5, "Network stack");
static IRQ_POLL_PENDING: AtomicBool = AtomicBool::new(false);

struct NetIrqHandler {
    nic: Arc<crate::drivers::net::VirtioNetDevice>,
}

impl IrqHandler for NetIrqHandler {
    fn handle_irq(&self, _irq: u32) {
        self.nic.ack_irq();
        poll_from_irq();
    }
}

pub(crate) fn init() {
    let device = EthernetDevice::new();
    let nic_irq = device.irq_number();
    let virtio_nic = device.virtio_nic();
    let mut addresses = vec![IpCidr::new(LOOPBACK.into(), 8)];
    let mut routes = Routes::new(BTreeMap::new());
    if device.has_nic() {
        addresses.insert(0, IpCidr::new(GUEST.into(), 24));
        routes.add_default_ipv4_route(GATEWAY).unwrap();
        println!("[net] VirtIO IPv4 {}", GUEST);
    }
    let mac = device.mac;
    let iface = InterfaceBuilder::new(device, Vec::new())
        .hardware_addr(mac.into())
        .neighbor_cache(NeighborCache::new(BTreeMap::new()))
        .ip_addrs(addresses)
        .routes(routes)
        .random_seed(timer::get_time() as u64)
        .finalize();
    *NETWORK.lock() = Some(Network {
        iface,
        reservations: Vec::new(),
        closing: Vec::new(),
        tcp_receive: BTreeMap::new(),
        tcp_listeners: BTreeMap::new(),
        udp_groups: Vec::new(),
        last_timer_poll: None,
        next_port: FIRST_EPHEMERAL,
        socket_count: 0,
        listener_gen: 0,
    });
    if let (Some(irq), Some(nic)) = (nic_irq, virtio_nic) {
        crate::trap::register_irq(irq, Arc::new(NetIrqHandler { nic }));
        println!("[net] VirtIO external IRQ {} enabled", irq);
    }
}

pub(crate) fn has_active_sockets() -> bool {
    NETWORK
        .lock()
        .as_ref()
        .map_or(false, |network| network.socket_count != 0 || !network.closing.is_empty())
}

pub(crate) fn poll_from_irq() {
    if let Some(mut guard) = NETWORK.try_lock() {
        IRQ_POLL_PENDING.store(false, Ordering::Relaxed);
        if let Some(network) = guard.as_mut() {
            if network.socket_count != 0 || !network.closing.is_empty() {
                network.last_timer_poll = Some(timer::get_time_ms());
                network.poll();
            }
        }
    } else {
        IRQ_POLL_PENDING.store(true, Ordering::Release);
    }
}

pub(crate) fn poll() {
    if let Some(network) = NETWORK.lock().as_mut() {
        if network.socket_count == 0 && network.closing.is_empty() {
            IRQ_POLL_PENDING.store(false, Ordering::Relaxed);
            return;
        }
        let forced = IRQ_POLL_PENDING.swap(false, Ordering::AcqRel);
        let now = timer::get_time_ms();
        if forced || network.last_timer_poll != Some(now) {
            network.last_timer_poll = Some(now);
            network.poll();
        }
    }
}

#[derive(Default)]
struct TcpReceive {
    fin: bool,
    bytes: Vec<u8>,
    offset: usize,
    in_gen: u64,
    out_gen: u64,
    prev_rx: usize,
    prev_tx: usize,
}

struct Network {
    iface: Interface<'static, EthernetDevice>,
    reservations: Vec<(Kind, IpEndpoint)>,
    closing: Vec<(SocketHandle, usize, Option<IpEndpoint>)>,
    tcp_receive: BTreeMap<SocketHandle, TcpReceive>,
    tcp_listeners: BTreeMap<SocketHandle, IpEndpoint>,
    udp_groups: Vec<udp::UdpGroup>,
    last_timer_poll: Option<usize>,
    next_port: u16,
    socket_count: usize,
    listener_gen: u64,
}

fn tcp_socket(receive: usize, send: usize) -> TcpSocket<'static> {
    TcpSocket::new(
        TcpSocketBuffer::new(vec![0; receive]),
        TcpSocketBuffer::new(vec![0; send]),
    )
}

fn arm_listener(socket: &mut TcpSocket, local: IpEndpoint) -> smoltcp::Result<()> {
    socket.listen(local)?;
    socket.set_timeout(Some(Duration::from_millis(HANDSHAKE_TIMEOUT_MS as u64)));
    Ok(())
}

impl Network {
    fn poll(&mut self) {
        if self.socket_count == 0 && self.closing.is_empty() {
            return;
        }
        let now = timer::get_time_ms();
        let mut changed = self.refresh_listeners();
        changed |= self.preserve_tcp_receive();
        self.transmit_datagrams();
        for (&handle, receive) in &mut self.tcp_receive {
            let socket = self.iface.get_socket::<TcpSocket>(handle);
            receive.prev_rx = socket.recv_queue();
            receive.prev_tx = socket.send_queue();
        }
        self.iface.device_mut().begin_poll();
        changed |= self.iface.poll(Instant::from_millis(now as i64)).unwrap_or(false);
        for (&handle, receive) in &mut self.tcp_receive {
            let socket = self.iface.get_socket::<TcpSocket>(handle);
            if socket.recv_queue() > receive.prev_rx {
                receive.in_gen = receive.in_gen.wrapping_add(1);
                changed = true;
            }
            if socket.send_queue() < receive.prev_tx {
                receive.out_gen = receive.out_gen.wrapping_add(1);
                changed = true;
            }
        }
        changed |= self.dispatch_datagrams();
        changed |= self.refresh_listeners();
        changed |= self.preserve_tcp_receive();
        let mut index = 0;
        while index < self.closing.len() {
            let (handle, deadline, reservation) = self.closing[index];
            if now >= deadline || !self.iface.get_socket::<TcpSocket>(handle).is_open() {
                self.remove(handle);
                if let Some(endpoint) = reservation {
                    self.unreserve(Kind::Tcp, endpoint);
                }
                self.closing.swap_remove(index);
                changed = true;
            } else {
                index += 1;
            }
        }
        if changed {
            crate::task::wake_poll_waiters();
        }
    }

    fn listen(&mut self, handle: SocketHandle, local: IpEndpoint) -> smoltcp::Result<()> {
        arm_listener(self.iface.get_socket::<TcpSocket>(handle), local)?;
        self.tcp_listeners.insert(handle, local);
        Ok(())
    }

    fn refresh_listeners(&mut self) -> bool {
        let mut changed = false;
        for (&handle, &local) in &self.tcp_listeners {
            let socket = self.iface.get_socket::<TcpSocket>(handle);
            match socket.state() {
                TcpState::Closed => {
                    let _ = arm_listener(socket, local);
                }
                TcpState::Established | TcpState::CloseWait => {
                    if socket.timeout().is_some() {
                        socket.set_timeout(None);
                        self.listener_gen = self.listener_gen.wrapping_add(1);
                        changed = true;
                    }
                }
                _ => {}
            }
        }
        changed
    }

    fn preserve_tcp_receive(&mut self) -> bool {
        let mut changed = false;
        for (&handle, receive) in &mut self.tcp_receive {
            let socket = self.iface.get_socket::<TcpSocket>(handle);
            let was_fin = receive.fin;
            match socket.state() {
                TcpState::CloseWait => receive.fin = true,
                TcpState::Closing | TcpState::LastAck | TcpState::TimeWait => {
                    receive.fin = true;
                    // The wire socket can discard its ring buffer after TIME-WAIT.
                    while socket.can_recv() {
                        let count = socket
                            .recv(|bytes| {
                                receive.bytes.extend_from_slice(bytes);
                                (bytes.len(), bytes.len())
                            })
                            .unwrap_or(0);
                        if count == 0 {
                            break;
                        }
                    }
                }
                _ => {}
            }
            if !was_fin && receive.fin {
                receive.in_gen = receive.in_gen.wrapping_add(1);
                changed = true;
            }
        }
        changed
    }

    fn allocate(&mut self, kind: Kind, receive: usize, send: usize) -> SysResult<SocketHandle> {
        if self.socket_count >= MAX_STACK_SOCKETS {
            return Err(Errno::ENOBUFS); // ENOBUFS
        }
        let handle = match kind {
            Kind::Tcp => self.iface.add_socket(tcp_socket(receive, send)),
            Kind::Udp => self.iface.add_socket(UdpSocket::new(
                UdpSocketBuffer::new(vec![UdpPacketMetadata::EMPTY; 16], vec![0; UDP_BUFFER]),
                UdpSocketBuffer::new(vec![UdpPacketMetadata::EMPTY], vec![0; UDP_BUFFER]),
            )),
        };
        self.socket_count += 1;
        if self.socket_count == 1 {
            crate::timer::arm_within_ms(10);
        }
        Ok(handle)
    }

    fn remove(&mut self, handle: SocketHandle) {
        self.tcp_receive.remove(&handle);
        self.tcp_listeners.remove(&handle);
        self.iface.remove_socket(handle);
        self.socket_count -= 1;
    }

    fn local_address(&self, address: IpAddress) -> bool {
        address == IpAddress::Ipv4(LOOPBACK)
            || (address == IpAddress::Ipv4(GUEST) && self.iface.device().has_nic())
    }

    fn source_for(&self, address: IpAddress) -> SysResult<IpAddress> {
        match address {
            IpAddress::Ipv4(address) if address == LOOPBACK => Ok(address.into()),
            IpAddress::Ipv4(address) if address.0[0] != 127 && self.iface.device().has_nic() => {
                Ok(GUEST.into())
            }
            _ => Err(Errno::ENETUNREACH), // ENETUNREACH
        }
    }

    fn reserve(&mut self, kind: Kind, mut local: IpEndpoint) -> SysResult<IpEndpoint> {
        if !local.addr.is_unspecified() && !self.local_address(local.addr) {
            return Err(Errno::EADDRNOTAVAIL); // EADDRNOTAVAIL
        }
        let in_use = |local: IpEndpoint| {
            self.reservations.iter().any(|&(protocol, other)| {
                kind == protocol
                    && other.port == local.port
                    && (local.addr == other.addr
                        || local.addr.is_unspecified()
                        || other.addr.is_unspecified())
            })
        };
        if local.port == 0 {
            for _ in FIRST_EPHEMERAL..=u16::MAX {
                local.port = self.next_port;
                self.next_port = self.next_port.checked_add(1).unwrap_or(FIRST_EPHEMERAL);
                if !in_use(local) {
                    self.reservations.push((kind, local));
                    return Ok(local);
                }
            }
            return Err(Errno::EADDRINUSE);
        }
        if in_use(local) {
            return Err(Errno::EADDRINUSE); // EADDRINUSE
        }
        self.reservations.push((kind, local));
        Ok(local)
    }

    fn unreserve(&mut self, kind: Kind, endpoint: IpEndpoint) {
        self.reservations.retain(|&entry| entry != (kind, endpoint));
    }
}
